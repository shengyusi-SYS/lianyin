//! 设置页面 — 七个路由分类
//!
//! Account / General / Network / Audio / Theme / Data / About
//!
//! 设计要点：
//! - 使用 ui_widget token 系统，所有颜色通过令牌绑定（ThemeTextColor / ThemeBackgroundColor / ThemeBorderColor）
//! - 使用 `children![]` 宏构建嵌套
//! - Tab 栏使用 `bg-accent-dim rounded-[10px]` 背景，激活态为 `bg-bg-card text-accent font-semibold shadow-sm`

mod about;
mod assisted_receiving;
mod audio;
pub(in crate::ui::view) use audio::create_region::{SyncRegionCreated, open as open_create_region};
pub(super) mod dialog_form;
pub(crate) use audio::zone_actions::{OpenZoneDeleteDialog, OpenZoneRenameDialog};
pub(crate) use audio::{
    OpenZoneOutputPicker, PreferenceField, open_output_details, output_add_to_zone_button, remove_zone_output,
    sync_preference_view, zone_mixing_panel, zone_preference_pane,
};
mod cli_path;
mod commercial_authorization;
#[cfg(test)]
mod commercial_authorization_tests;
mod data;
mod font_dialog;
mod general;
mod network;
#[cfg(target_os = "android")]
pub(crate) use network::copy_to_clipboard;
mod renderer;
pub(crate) mod theme;

use crate::router_setup::*;
use crate::ui::viewport::ViewportSize;
use crate::ui::widget::setting_row::{
    settings_row, settings_row_copy, settings_row_description, settings_row_title, settings_row_with_copy,
    settings_row_with_initial_switch, settings_row_with_real_select, settings_row_with_switch,
};
use crate::{
    display_invalidation::{DisplayInvalidation, DisplayRead},
    emit_handler::DeviceRestoreRefreshState,
    plugin::AsyncTask,
    plugin::svg_icon::{ResSvgIcons, SvgIconsArc},
    ui::ui_event::{
        AccessRequestReceived, DeviceRestoreChanged, DevicesChanged, PendingRequestsChanged, WarningEvent,
        ZoneListChanged,
    },
};
use bevy::{
    ecs::{relationship::RelatedSpawner, system::SystemParam, world::CommandQueue},
    prelude::*,
    scene::Scene,
    ui_widgets::{Button, observe},
};
use bevy_flair::prelude::ClassList;
use bevy_ui_router::prelude::{DefaultOutlet, RouteQueries, RouteScroll};
use lianyin_share::structs::{
    emit::DeviceRestoreChangeScope,
    invoke::{GetRemoteRelationRestoreAuthorityInvoke, InvokeSenderTrait, SetFrontendSettingsInvoke},
    player_state::{AudioDeviceInfoSerializable, ZoneInfo},
};
use std::collections::HashMap;
use tracing::{error, info, warn};
use ui_widget::{
    TapActivate, ThemeBackgroundColor, ThemeBorderColor, ThemeTextColor,
    design_system::{ButtonKind, labelled_button},
    tokens,
};

/// Keep the chosen layout for this session even if persistence is unavailable.
pub(super) fn remember_layout(change: SetFrontendSettingsInvoke) -> crate::plugin::AsyncTask {
    crate::plugin::AsyncTask::spawn(async move |sender| {
        let mut queue = bevy::ecs::world::CommandQueue::default();
        if let Err(error) = sender.set_frontend_settings(change).await {
            warn!(%error,"Could not save the selected layout");
            queue.push(|world: &mut World| {
                world.trigger(crate::ui::ui_event::WarningEvent {
                    i18n_key: "settings-appearance-save-failed".into(),
                    args: Default::default(),
                })
            });
        }
        Ok(queue)
    })
}

use uuid::Uuid;

fn remote_relation_restore_absent(
    snapshot: &lianyin_share::structs::invoke::GetRemoteRelationRestoreAuthorityReturn,
) -> bool {
    snapshot.terminal_delete_pending || snapshot.relation.is_none()
}

fn remove_terminal_remote_relation_from_zones(zones: &mut [ZoneInfo], relation_device_id: &str) {
    for zone in zones {
        zone.devices.retain(|device_id| device_id != relation_device_id);
    }
}

use self::about::about_tab_content;
pub(super) use self::audio::open_output_claims_button;
use self::audio::{
    DeviceSettingsDialogOpenGate, audio_tab_content, cleanup_retired_device_projections,
    clear_device_settings_dialog_open_gate, expire_remote_claim_pending, on_devices_changed_device_settings_dialog,
    on_hw_occupy_settings_mounted, on_open_device_settings_dialog, on_open_force_release_dialog,
    on_open_pending_hw_occupy_claims_dialog, on_open_remote_claim_pending_dialog, on_open_zone_rename_dialog,
    on_pending_hw_occupy_claims_changed_audio, on_remote_claim_resolution,
    refresh_matching_device_settings_dialog_only, refresh_output_zone_relations, replace_audio_device_list_projection,
};
use self::commercial_authorization::{
    ActiveCommercialAuthorizationTarget, CommercialAuthorizationUiState, ReloadCommercialAuthorization,
    activate_commercial_authorization_target, cleanup_stale_commercial_authorization_target,
    deactivate_commercial_authorization_target, on_commercial_action_requested, on_commercial_authorization_changed,
    on_reload_commercial_authorization, render_commercial_authorization_content,
};
use self::data::{data_tab_content, on_confirm_data_cleanup, on_open_data_cleanup_dialog};
use self::font_dialog::{
    FontDialogSessionCounter, on_close_font_dialog, on_font_dialog_preview_resolved, on_font_dialog_state_inserted,
    on_font_dialog_state_removed, on_mount_font_dialog, on_open_font_dialog,
};
use self::general::{general_tab_content, on_general_mounted};
use self::network::{
    ActiveRemoteClientsHost, cleanup_stale_remote_clients_host, deactivate_remote_clients_host,
    on_commercial_authorization_changed_settings_network, on_discovery_candidates_changed_settings,
    on_local_identity_changed_settings, on_network_relationships_refreshed_settings,
    on_network_status_changed_settings, on_open_add_direct_dialog, on_open_listen_port_dialog,
    on_open_pairing_qr_dialog, on_open_permission_dialog, on_open_readonly_permission_dialog,
    on_open_relinquish_inbound_access_dialog, on_open_remote_rename_dialog, on_open_rename_dialog,
    on_peer_identity_changed_settings, on_refresh_pending_area, on_trust_tab_changed,
};
use self::theme::theme_tab_content;
use super::pending_requests::{PendingRead, PendingReads};

pub(crate) fn activate_onboarding_commercial_target(
    world: &mut World,
    owner: Entity,
) -> commercial_authorization::CommercialAuthorizationUiEpoch {
    activate_commercial_authorization_target(
        world,
        owner,
        commercial_authorization::CommercialAuthorizationSurface::Onboarding,
    )
}

pub(crate) use self::network::{
    IrohRelayStatusChanged, PairingProgress, RefreshPendingArea, RemoteClientsRegion, connection_device_qr,
    device_pairing_actions, onboarding_pending_retry_loading, sync_pending_section,
};

pub(crate) fn deactivate_onboarding_commercial_target(world: &mut World, owner: Entity) -> bool {
    deactivate_commercial_authorization_target(world, owner)
}

pub(crate) fn onboarding_commercial_access(
    world: &World,
) -> Option<lianyin_share::structs::commercial_authorization::CommercialAccessView> {
    world
        .get_resource::<CommercialAuthorizationUiState>()
        .and_then(CommercialAuthorizationUiState::access)
}

pub(crate) fn onboarding_hosts_ready(world: &World) -> bool {
    world.contains_resource::<CommercialAuthorizationUiState>()
        && world.contains_resource::<ActiveCommercialAuthorizationTarget>()
        && world.contains_resource::<ActiveRemoteClientsHost>()
}

pub(crate) fn seed_commercial_status_from_startup(
    world: &mut World,
    view: lianyin_share::structs::commercial_authorization::CommercialAuthorizationView,
) {
    if let Some(mut state) = world.get_resource_mut::<CommercialAuthorizationUiState>() {
        state.seed_from_startup(view);
    }
}

pub(crate) fn render_onboarding_commercial_target(world: &mut World) {
    render_commercial_authorization_content(world);
    world.commands().trigger(ReloadCommercialAuthorization::cached());
}

pub(crate) fn activate_onboarding_remote_clients_host(world: &mut World, owner: Entity) -> Option<u64> {
    if let Some((active_owner, generation)) = world.resource::<ActiveRemoteClientsHost>().active() {
        if active_owner == owner {
            return Some(generation);
        }
        let active_owner_is_current = world
            .get::<network::RemoteClientsHostOwner>(active_owner)
            .is_some_and(|marker| marker.generation == generation);
        if active_owner_is_current {
            return None;
        }
        world
            .resource_mut::<ActiveRemoteClientsHost>()
            .deactivate_owner(active_owner);
    }
    let generation = world.resource_mut::<ActiveRemoteClientsHost>().try_activate(owner)?;
    world
        .entity_mut(owner)
        .insert(network::RemoteClientsHostOwner { generation });
    Some(generation)
}

pub(crate) fn deactivate_onboarding_remote_clients_host(world: &mut World, owner: Entity) {
    deactivate_remote_clients_host(world, owner);
}

pub(crate) fn onboarding_remote_clients_host_matches(world: &World, owner: Entity, generation: u64) -> bool {
    world
        .get_resource::<ActiveRemoteClientsHost>()
        .is_some_and(|active| active.matches(owner, generation))
}

pub(crate) use network::{DeviceListState, onboarding_remote_clients_error_region, onboarding_remote_clients_region};

pub(crate) fn apply_onboarding_pending_request_snapshot(
    world: &mut World,
    pending: Option<Vec<lianyin_share::structs::invoke::PendingRequestInfo>>,
    icons: SvgIconsArc,
    i18n: crate::i18n::I18n,
) {
    network::apply_onboarding_pending_request_snapshot(world, pending, icons, i18n)
}

pub(crate) fn onboarding_network_running(world: &World) -> bool {
    network::network_running_from_world(world)
}

pub(crate) fn onboarding_remote_clients_ready(world: &mut World) -> bool {
    let mut query = world.query_filtered::<&NetworkTabContentState, With<network::RemoteClientsRegion>>();
    query
        .single(world)
        .is_ok_and(|state| *state == NetworkTabContentState::Ready)
}

// ─── Plugin ─────────────────────────────────────────────────────────────────

pub struct SettingsPlugin;
impl Plugin for SettingsPlugin {
    fn build(&self, app: &mut App) {
        cli_path::install(app);
        audio::create_region::install(app);
        network::install_pairing_feedback(app);
        network::install_find_device_dialog(app);
        network::install_iroh_relay_status(app);
        app.init_resource::<data::logs::LogActionState>()
            .add_observer(data::logs::on_directory_selected)
            .add_observer(data::logs::on_export_logs)
            .init_resource::<FontDialogSessionCounter>()
            .init_resource::<DeviceSettingsDialogOpenGate>()
            .init_resource::<audio::zone_add_device::AddDeviceRequests>()
            .init_resource::<audio::zone_preferences::ZonePreferenceRequests>()
            .init_resource::<CommercialAuthorizationUiState>()
            .init_resource::<ActiveCommercialAuthorizationTarget>()
            .init_resource::<ActiveRemoteClientsHost>()
            .add_systems(
                Update,
                font_dialog::sync_font_labels.run_if(any_with_component::<font_dialog::FontTarget>),
            )
            .add_observer(on_mount_font_dialog)
            .add_observer(on_close_font_dialog)
            .add_observer(on_open_font_dialog)
            .add_observer(on_font_dialog_state_inserted)
            .add_observer(on_font_dialog_preview_resolved)
            .add_observer(on_font_dialog_state_removed)
            .add_observer(on_zone_list_changed_settings)
            .add_observer(on_devices_changed_settings)
            .add_observer(on_refresh_audio_device_projection)
            .add_observer(on_device_restore_changed_settings)
            .add_observer(on_open_settings_category)
            .add_observer(on_settings_back_to_categories)
            .add_observer(on_reload_commercial_authorization)
            .add_observer(on_commercial_authorization_changed)
            .add_observer(on_commercial_authorization_changed_settings_network)
            .add_observer(on_commercial_action_requested)
            .add_observer(on_reload_audio_projection)
            .add_observer(on_reload_network_tab)
            .add_observer(on_open_data_cleanup_dialog)
            .add_observer(on_confirm_data_cleanup)
            .add_observer(on_discovery_candidates_changed_settings)
            .add_observer(on_local_identity_changed_settings)
            .add_observer(on_peer_identity_changed_settings)
            .add_observer(on_network_relationships_refreshed_settings)
            .add_observer(on_network_status_changed_settings)
            .add_observer(on_open_rename_dialog)
            .add_observer(on_open_remote_rename_dialog)
            .add_observer(on_open_add_direct_dialog)
            .add_observer(on_open_pairing_qr_dialog)
            .add_observer(on_open_listen_port_dialog)
            .add_observer(on_trust_tab_changed)
            .add_observer(on_refresh_pending_area::<AccessRequestReceived>)
            .add_observer(on_refresh_pending_area::<PendingRequestsChanged>)
            .add_observer(on_open_permission_dialog)
            .add_observer(on_open_readonly_permission_dialog)
            .add_observer(on_open_relinquish_inbound_access_dialog)
            .add_observer(on_refresh_pending_area::<RefreshPendingArea>)
            .add_observer(on_general_mounted)
            .add_observer(general::on_display_control_mounted)
            .add_observer(on_hw_occupy_settings_mounted)
            .add_observer(on_pending_hw_occupy_claims_changed_audio)
            .add_observer(on_open_pending_hw_occupy_claims_dialog)
            .add_observer(on_devices_changed_device_settings_dialog)
            .add_observer(on_open_device_settings_dialog)
            .add_observer(on_open_force_release_dialog)
            .add_observer(on_open_remote_claim_pending_dialog)
            .add_observer(on_remote_claim_resolution)
            .add_systems(Update, expire_remote_claim_pending)
            .add_observer(audio::zone_actions::open_zone_output_picker)
            .add_observer(audio::zone_actions::on_devices_changed_zone_output_picker)
            .add_observer(audio::zone_actions::on_zone_list_changed_zone_output_picker)
            .add_observer(audio::zone_actions::open_zone_delete_dialog)
            .add_observer(audio::zone_add_device::on_join_progress)
            .add_observer(audio::zone_add_device::refresh_pending_joins)
            .add_observer(on_open_zone_rename_dialog);
        app.add_systems(
            Update,
            (
                data::logs::sync_buttons,
                data::logs::mount_level,
                clear_device_settings_dialog_open_gate,
                cleanup_stale_commercial_authorization_target,
                cleanup_retired_device_projections,
                cleanup_stale_remote_clients_host,
                sync_settings_navigation_layout.after(PageNavigationSet::Published),
                sync_settings_account_summary.run_if(resource_changed::<CommercialAuthorizationUiState>),
                audio::zone_preferences::sync_preference_panes,
                (
                    audio::zone_mixing::load,
                    (audio::zone_mixing::sync, audio::zone_mixing::latency::sync),
                )
                    .chain(),
                audio::zone_add_device::sync_add_device_badges,
            ),
        );
        info!("SettingsPlugin initialized");
    }
}

fn on_device_restore_changed_settings(
    ev: On<DeviceRestoreChanged>,
    mut commands: Commands,
    mut tab_content: Query<(Entity, &mut AudioTabRefreshState), With<SettingsTabContent>>,
    tab_res: Option<Res<SettingsTab>>,
    source: Option<Res<DisplayInvalidation>>,
) {
    let read = source
        .as_deref()
        .map(DisplayInvalidation::device_read)
        .unwrap_or_default();
    let scope = ev.message.scope.clone();
    let revision_hint = ev.message.share_revision;
    let generation = ev.refresh_generation;
    let render_audio = matches!(tab_res.as_deref(), Some(SettingsTab::Audio));
    let mut reload = None;
    let audio_target = if render_audio {
        tab_content.single_mut().ok().map(|(entity, mut state)| {
            let observation = match state.phase {
                AudioProjectionPhase::Loading { .. } => {
                    state.mark_loading_dirty();
                    None
                }
                AudioProjectionPhase::LoadFailed => {
                    reload = state.retry_failed_bootstrap().map(|ticket| ReloadAudioProjection {
                        content_entity: entity,
                        ticket,
                    });
                    None
                }
                AudioProjectionPhase::Ready => state.observe_ready(),
                AudioProjectionPhase::Inactive => None,
            };
            (entity, observation)
        })
    } else {
        None
    };
    if let Some(reload) = reload {
        commands.trigger(reload);
    }
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let mut local_devices = None;
        let mut remote_audio_payload = None;
        let (authority_revision, remote_relation_absent) = match &scope {
            DeviceRestoreChangeScope::LocalDevice { stable_device_id } => {
                let devices = ivk.get_output_devices().await?;
                let revision = devices
                    .iter()
                    .find(|device| &device.id == stable_device_id)
                    .map(|device| device.share_revision);
                let viewer = ivk.get_local_identity().await?.public_key.parse()?;
                local_devices = Some((viewer, devices));
                (revision, false)
            }
            DeviceRestoreChangeScope::RemoteRelation {
                owner_endpoint_id,
                stable_device_id,
            } => {
                if audio_target
                    .as_ref()
                    .is_some_and(|(_, observation)| observation.is_some())
                {
                    remote_audio_payload = Some(fetch_audio_tab_payload(&ivk).await?);
                }
                let snapshot = ivk
                    .get_remote_relation_restore_authority(GetRemoteRelationRestoreAuthorityInvoke {
                        owner_endpoint_id: *owner_endpoint_id,
                        stable_device_id: stable_device_id.clone(),
                    })
                    .await?;
                (
                    snapshot.relation.as_ref().map(|relation| relation.share_revision),
                    remote_relation_restore_absent(&snapshot),
                )
            }
        };

        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            let Some(mut refresh_state) = world.get_resource_mut::<DeviceRestoreRefreshState>() else {
                return;
            };
            if !refresh_state.should_apply_final_snapshot(&scope, generation, authority_revision) {
                return;
            }

            let terminal_toast = match &scope {
                DeviceRestoreChangeScope::RemoteRelation { stable_device_id, .. } if remote_relation_absent => {
                    refresh_state
                        .should_show_terminal_toast(stable_device_id, revision_hint)
                        .then_some(WarningEvent {
                            i18n_key: "settings-audio-terminal-relation-removed".to_string(),
                            args: HashMap::new(),
                        })
                }
                DeviceRestoreChangeScope::LocalDevice { .. } => None,
                DeviceRestoreChangeScope::RemoteRelation { .. } => None,
            };
            drop(refresh_state);
            if let Some(toast) = terminal_toast {
                world.commands().trigger(toast);
            }

            // Business terminal feedback above retains the original scope/revision
            // delivery; only this attached display read can be superseded.
            if !read.is_current() {
                return;
            }
            if let DeviceRestoreChangeScope::LocalDevice { stable_device_id } = &scope {
                let local_device = local_devices
                    .as_ref()
                    .and_then(|(_, devices)| devices.iter().find(|device| &device.id == stable_device_id))
                    .cloned();
                if let Some((content_entity, Some(observation))) = audio_target
                    && matches!(world.get_resource::<SettingsTab>(), Some(SettingsTab::Audio))
                {
                    let ticket = world
                        .get_mut::<AudioTabRefreshState>(content_entity)
                        .and_then(|mut state| state.reserve_unchanged_from(observation, true, false));
                    if ticket.is_some()
                        && let Some((viewer, devices)) = local_devices.take()
                    {
                        replace_audio_device_list_projection(viewer, world, devices);
                    }
                }
                refresh_matching_device_settings_dialog_only(world, &scope, local_device.as_ref());
                return;
            }

            let Some((content_entity, Some(observation))) = audio_target else {
                return;
            };
            if !matches!(world.get_resource::<SettingsTab>(), Some(SettingsTab::Audio)) {
                return;
            }
            let Some(ticket) = world
                .get_mut::<AudioTabRefreshState>(content_entity)
                .and_then(|mut state| state.reserve_unchanged_from(observation, true, true))
            else {
                return;
            };
            let Some((viewer, mut zones, devices)) = remote_audio_payload.take() else {
                return;
            };
            if ticket.zone_list_generation.is_some()
                && remote_relation_absent
                && let DeviceRestoreChangeScope::RemoteRelation {
                    owner_endpoint_id: _,
                    stable_device_id,
                } = &scope
            {
                remove_terminal_remote_relation_from_zones(&mut zones, stable_device_id);
            }

            if ticket.device_list_generation.is_some() {
                replace_audio_device_list_projection(viewer, world, devices);
            }
            if ticket.zone_list_generation.is_some() {
                refresh_output_zone_relations(world, &zones);
            }
        });
        Ok(cq)
    }));
}

// ─── Tab 定义 ────────────────────────────────────────────────────────────────

#[derive(Resource, Default, Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum SettingsTab {
    #[default]
    Account,
    General,
    Theme,
    Audio,
    Network,
    Data,
    About,
}

impl SettingsTab {
    fn label(&self, i18n: &crate::i18n::I18n) -> String {
        match self {
            Self::Account => i18n.t("settings-tab-account"),
            Self::General => i18n.t("settings-tab-general"),
            Self::Theme => i18n.t("settings-tab-theme"),
            Self::Audio => i18n.t("settings-tab-audio"),
            Self::Network => i18n.t("settings-tab-network"),
            Self::Data => i18n.t("settings-tab-data"),
            Self::About => i18n.t("settings-tab-about"),
        }
    }
    fn all() -> &'static [SettingsTab] {
        &[Self::Account, Self::General, Self::Theme, Self::Data, Self::About]
    }

    fn available(self, local_preview: bool) -> bool {
        !local_preview || !matches!(self, Self::Account | Self::Network)
    }
}

pub(super) const fn desktop_only_setting_visible(is_mobile: bool) -> bool {
    !is_mobile
}

// ─── Components ─────────────────────────────────────────────────────────────

#[derive(Component, Default, Clone)]
pub(crate) struct SettingsPage;
#[derive(Component)]
struct SettingsTabBtn(SettingsTab);

#[derive(Component)]
struct SettingsAccountSummary;
#[derive(Component, Default, Clone)]
pub(crate) struct SettingsTabContent;

#[derive(Component, Default, Clone)]
struct SettingsSceneRoot;
#[derive(Component, Default, Clone)]
struct SettingsLayout;
#[derive(Component, Default, Clone)]
#[require(ui_widget::EnhancedScroll)]
struct SettingsCategoryPanel;
#[derive(Component, Default, Clone)]
struct SettingsDetailPanel;
#[derive(Component, Default, Clone)]
struct SettingsDetailHeader;
#[derive(Component)]
struct SettingsDetailTitle;
#[derive(Component)]
struct SettingsDetailBack;

pub(super) fn detail_back(world: &mut World) -> Option<Entity> {
    world
        .query_filtered::<Entity, With<SettingsDetailBack>>()
        .single(world)
        .ok()
}
#[derive(Component)]
struct SettingsCategoryChevron(bool);
#[derive(Component)]
struct SettingsCategoryInk {
    tab: SettingsTab,
    muted: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum SettingsMobilePane {
    Categories,
    #[default]
    Detail,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AudioProjectionPhase {
    Inactive,
    Loading { dirty: bool },
    LoadFailed,
    Ready,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AudioProjectionTicket {
    refresh_token: Uuid,
    device_list_generation: Option<u64>,
    zone_list_generation: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AudioProjectionObservation {
    refresh_token: Uuid,
    device_list_generation: u64,
    zone_list_generation: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AudioBootstrapDecision {
    Ignore,
    Reload(AudioProjectionTicket),
    Failed,
    Ready,
}

impl AudioBootstrapDecision {
    #[cfg(test)]
    fn reload_ticket(self) -> Option<AudioProjectionTicket> {
        match self {
            Self::Reload(ticket) => Some(ticket),
            Self::Ignore | Self::Failed | Self::Ready => None,
        }
    }

    #[cfg(test)]
    fn is_ready(self) -> bool {
        self == Self::Ready
    }
}

#[derive(Component, Debug)]
struct AudioTabRefreshState {
    refresh_token: Uuid,
    device_list_generation: u64,
    zone_list_generation: u64,
    phase: AudioProjectionPhase,
    device_refresh: Option<AudioProjectionTicket>,
    device_refresh_dirty: bool,
}

#[derive(Event)]
struct ReloadAudioProjection {
    content_entity: Entity,
    ticket: AudioProjectionTicket,
}

impl Default for AudioTabRefreshState {
    fn default() -> Self {
        Self {
            refresh_token: Uuid::now_v7(),
            device_list_generation: 0,
            zone_list_generation: 0,
            phase: AudioProjectionPhase::Inactive,
            device_refresh: None,
            device_refresh_dirty: false,
        }
    }
}

impl AudioTabRefreshState {
    fn rotate_lifecycle(&mut self, phase: AudioProjectionPhase) {
        self.refresh_token = Uuid::now_v7();
        self.device_list_generation = 0;
        self.zone_list_generation = 0;
        self.phase = phase;
        self.device_refresh = None;
        self.device_refresh_dirty = false;
    }

    fn reserve(&mut self, wants_device: bool, wants_zone: bool) -> AudioProjectionTicket {
        let device = wants_device
            .then(|| self.device_list_generation.checked_add(1))
            .flatten();
        let zone = wants_zone.then(|| self.zone_list_generation.checked_add(1)).flatten();
        if (wants_device && device.is_none()) || (wants_zone && zone.is_none()) {
            self.rotate_lifecycle(self.phase);
            if wants_device {
                self.device_list_generation = 1;
            }
            if wants_zone {
                self.zone_list_generation = 1;
            }
        } else {
            if let Some(generation) = device {
                self.device_list_generation = generation;
            }
            if let Some(generation) = zone {
                self.zone_list_generation = generation;
            }
        }
        AudioProjectionTicket {
            refresh_token: self.refresh_token,
            device_list_generation: wants_device.then_some(self.device_list_generation),
            zone_list_generation: wants_zone.then_some(self.zone_list_generation),
        }
    }

    fn begin_bootstrap(&mut self) -> AudioProjectionTicket {
        self.rotate_lifecycle(AudioProjectionPhase::Loading { dirty: false });
        self.reserve(true, true)
    }

    fn mark_loading_dirty(&mut self) -> bool {
        match &mut self.phase {
            AudioProjectionPhase::Loading { dirty } => {
                let changed = !*dirty;
                *dirty = true;
                changed
            }
            AudioProjectionPhase::Inactive | AudioProjectionPhase::LoadFailed | AudioProjectionPhase::Ready => false,
        }
    }

    fn finish_bootstrap(&mut self, ticket: AudioProjectionTicket) -> AudioBootstrapDecision {
        if !self.accepts_device(ticket) || !self.accepts_zone(ticket) {
            return AudioBootstrapDecision::Ignore;
        }
        match self.phase {
            AudioProjectionPhase::Loading { dirty: true } => {
                self.phase = AudioProjectionPhase::Loading { dirty: false };
                AudioBootstrapDecision::Reload(self.reserve(true, true))
            }
            AudioProjectionPhase::Loading { dirty: false } => {
                self.phase = AudioProjectionPhase::Ready;
                AudioBootstrapDecision::Ready
            }
            AudioProjectionPhase::Inactive | AudioProjectionPhase::LoadFailed | AudioProjectionPhase::Ready => {
                AudioBootstrapDecision::Ignore
            }
        }
    }

    fn fail_bootstrap(&mut self, ticket: AudioProjectionTicket) -> bool {
        if !self.accepts_device(ticket)
            || !self.accepts_zone(ticket)
            || !matches!(self.phase, AudioProjectionPhase::Loading { .. })
        {
            return false;
        }
        self.phase = AudioProjectionPhase::LoadFailed;
        true
    }

    fn retry_failed_bootstrap(&mut self) -> Option<AudioProjectionTicket> {
        if self.phase != AudioProjectionPhase::LoadFailed {
            return None;
        }
        self.phase = AudioProjectionPhase::Loading { dirty: false };
        Some(self.reserve(true, true))
    }

    fn observe_ready(&self) -> Option<AudioProjectionObservation> {
        (self.phase == AudioProjectionPhase::Ready).then_some(AudioProjectionObservation {
            refresh_token: self.refresh_token,
            device_list_generation: self.device_list_generation,
            zone_list_generation: self.zone_list_generation,
        })
    }

    fn reserve_unchanged_from(
        &mut self,
        observation: AudioProjectionObservation,
        wants_device: bool,
        wants_zone: bool,
    ) -> Option<AudioProjectionTicket> {
        if self.phase != AudioProjectionPhase::Ready || self.refresh_token != observation.refresh_token {
            return None;
        }
        let device_unchanged = wants_device && self.device_list_generation == observation.device_list_generation;
        let zone_unchanged = wants_zone && self.zone_list_generation == observation.zone_list_generation;
        if !device_unchanged && !zone_unchanged {
            return None;
        }
        Some(self.reserve(device_unchanged, zone_unchanged))
    }

    fn reserve_devices_and_zones(&mut self) -> Option<AudioProjectionTicket> {
        (self.phase == AudioProjectionPhase::Ready).then(|| self.reserve(true, true))
    }

    fn reserve_zone_list(&mut self) -> Option<AudioProjectionTicket> {
        (self.phase == AudioProjectionPhase::Ready).then(|| self.reserve(false, true))
    }

    fn accepts_device(&self, ticket: AudioProjectionTicket) -> bool {
        ticket.refresh_token == self.refresh_token
            && ticket
                .device_list_generation
                .is_some_and(|generation| generation == self.device_list_generation)
    }

    fn accepts_zone(&self, ticket: AudioProjectionTicket) -> bool {
        ticket.refresh_token == self.refresh_token
            && ticket
                .zone_list_generation
                .is_some_and(|generation| generation == self.zone_list_generation)
    }
}

fn on_reload_audio_projection(
    ev: On<ReloadAudioProjection>,
    mut commands: Commands,
    source: Option<Res<DisplayInvalidation>>,
) {
    let read = source
        .as_deref()
        .map(DisplayInvalidation::device_read)
        .unwrap_or_default();
    let content_entity = ev.content_entity;
    let ticket = ev.ticket;
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let result = fetch_audio_tab_payload(&ivk).await;
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            if !matches!(world.get_resource::<SettingsTab>(), Some(SettingsTab::Audio)) {
                return;
            }
            let decision = {
                let Some(mut state) = world.get_mut::<AudioTabRefreshState>(content_entity) else {
                    return;
                };
                if !read.is_current() {
                    if matches!(state.phase, AudioProjectionPhase::Loading { dirty: true }) {
                        state.finish_bootstrap(ticket)
                    } else {
                        state.fail_bootstrap(ticket);
                        AudioBootstrapDecision::Ignore
                    }
                } else if matches!(state.phase, AudioProjectionPhase::Loading { dirty: true }) {
                    state.finish_bootstrap(ticket)
                } else {
                    match &result {
                        Ok(_) => state.finish_bootstrap(ticket),
                        Err(error) => {
                            warn!(
                                ?error,
                                "Settings Audio: bootstrap payload failed; preserving current content"
                            );
                            if state.fail_bootstrap(ticket) {
                                AudioBootstrapDecision::Failed
                            } else {
                                AudioBootstrapDecision::Ignore
                            }
                        }
                    }
                }
            };
            match decision {
                AudioBootstrapDecision::Ignore => {}
                AudioBootstrapDecision::Failed => {
                    for placeholder in audio_loading_placeholders(world, content_entity) {
                        let i18n = world.resource::<crate::i18n::I18n>();
                        let message = i18n.t("settings-audio-load-failed");
                        let retry = i18n.t("settings-audio-retry-revoke");
                        let mut panel = world.entity_mut(placeholder);
                        panel.despawn_children();
                        panel.with_children(|ui| {
                            ui.spawn((
                                Text::new(message),
                                TextFont {
                                    font_size: bevy::text::FontSize::Px(14.0),
                                    ..default()
                                },
                                ThemeTextColor(tokens::TEXT_MUTED),
                            ));
                            ui.spawn((
                                labelled_button(retry, ButtonKind::Secondary, None),
                                observe(
                                    move |_: On<TapActivate>,
                                          mut states: Query<&mut AudioTabRefreshState>,
                                          mut commands: Commands| {
                                        if let Ok(mut state) = states.get_mut(content_entity)
                                            && let Some(ticket) = state.retry_failed_bootstrap()
                                        {
                                            commands.trigger(ReloadAudioProjection { content_entity, ticket });
                                        }
                                    },
                                ),
                            ));
                        });
                    }
                }
                AudioBootstrapDecision::Reload(ticket) => {
                    world
                        .commands()
                        .trigger(ReloadAudioProjection { content_entity, ticket });
                }
                AudioBootstrapDecision::Ready => {
                    let Ok((viewer, zones, devices)) = result else {
                        return;
                    };
                    apply_audio_tab_payload(viewer, world, content_entity, zones, devices);
                }
            }
        });
        Ok(cq)
    }));
}

#[derive(Component)]
struct NetworkTabRefreshState {
    token: Uuid,
    in_flight: Option<Uuid>,
    local_read: Option<(u64, Uuid)>,
    dirty: bool,
    confirmed_clients: Option<(crate::ui::ui_event::ClientSnapshot, DisplayRead)>,
}

#[derive(Component, Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NetworkTabContentState {
    Loading,
    Ready,
    Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NetworkTabLoadDecision {
    IgnoreStale,
    RenderReady,
    RenderError,
    PreserveReady,
}

// ─── Events ─────────────────────────────────────────────────────────────────

#[derive(Event)]
struct OpenSettingsCategory(SettingsTab);

#[derive(Event)]
struct SettingsBackToCategories;

#[derive(Event)]
pub(crate) struct ReloadNetworkTab {
    pub(crate) preserve_ready: bool,
}

pub(crate) fn decide_network_tab_load_application(
    current_tab: SettingsTab,
    current_state: NetworkTabContentState,
    current_token: Uuid,
    result_token: Uuid,
    preserve_ready: bool,
    result_ok: bool,
) -> NetworkTabLoadDecision {
    if current_tab != SettingsTab::Network || current_token != result_token {
        return NetworkTabLoadDecision::IgnoreStale;
    }
    if result_ok {
        return NetworkTabLoadDecision::RenderReady;
    }
    if preserve_ready && current_state == NetworkTabContentState::Ready {
        NetworkTabLoadDecision::PreserveReady
    } else {
        NetworkTabLoadDecision::RenderError
    }
}

#[cfg(test)]
mod initial_tab_tests {
    use crate::router_setup::PageArgs;
    use crate::ui::viewport::ViewportPlugin;
    use bevy::{asset::AssetPlugin, prelude::*};
    use bevy_resvg::prelude::{SvgAsset, SvgPlugin};
    use ui_widget::{ThemeBackgroundColor, tokens};

    use super::network::{ActiveRemoteClientsHost, RemoteClientsHostOwner, deactivate_remote_clients_host};
    use super::{
        ActiveCommercialAuthorizationTarget, CommercialAuthorizationUiState, NetworkTabContentState,
        ReloadCommercialAuthorization, ReloadNetworkTab, SettingsTab, SettingsTabBtn, SettingsTabContent,
        build_settings_page, initial_settings_tab,
    };
    use crate::{
        i18n::build_i18n,
        plugin::svg_icon::{Icons, ResSvgIcons},
    };

    #[derive(Resource, Default)]
    struct InitialReloads {
        network: usize,
        commercial: usize,
        audio: usize,
    }

    #[test]
    fn exit_control_mounts_with_category_layout() {
        let mut world = World::new();
        let i18n = build_i18n("en");
        for (mobile, height) in [(false, 44.0), (true, 54.0)] {
            let button = world
                .spawn(super::exit_app_row(
                    bevy_resvg::prelude::UiSvg(Handle::default()),
                    &i18n,
                    mobile,
                ))
                .id();
            assert!(world.get::<bevy::ui_widgets::Button>(button).is_some());
            let layout = world.get::<Node>(button).expect("exit button layout");
            assert_eq!(layout.width, Val::Percent(100.0));
            assert_eq!(layout.min_height, Val::Px(height));
        }
    }

    fn settings_test_app() -> App {
        let mut app = App::new();
        app.add_plugins((
            MinimalPlugins,
            AssetPlugin::default(),
            bevy::scene::ScenePlugin,
            SvgPlugin,
            ViewportPlugin,
        ));
        app.init_resource::<Assets<Image>>();
        app.init_asset::<SvgAsset>();
        app.insert_resource(build_i18n("en"));
        let asset_server = app.world().resource::<AssetServer>().clone();
        app.insert_resource(ResSvgIcons {
            icons: Icons::new(asset_server),
        });
        app.init_resource::<ActiveCommercialAuthorizationTarget>()
            .init_resource::<CommercialAuthorizationUiState>()
            .init_resource::<InitialReloads>()
            .add_observer(|_: On<ReloadNetworkTab>, mut reloads: ResMut<InitialReloads>| reloads.network += 1)
            .add_observer(
                |_: On<ReloadCommercialAuthorization>, mut reloads: ResMut<InitialReloads>| reloads.commercial += 1,
            );
        app
    }

    #[test]
    fn routed_settings_controls_follow_history_and_resize_without_private_navigation() {
        use crate::router_setup::{
            PageNavigationSet, PageNavigationState, R_SETTINGS, R_SETTINGS_GENERAL, push_page_fixture,
            register_page_fixture,
            test_support::{TestNavigationPlugin, settle_navigation},
        };
        use bevy_ui_router::ecs::RouterScheduleSet;
        for from_index in [true, false] {
            let mut app = settings_test_app();
            app.insert_resource(super::ViewportSize::Compact)
                .init_resource::<ui_widget::UiTheme>()
                .init_resource::<ActiveRemoteClientsHost>()
                .add_plugins(TestNavigationPlugin)
                .add_observer(super::on_open_settings_category)
                .add_observer(super::on_settings_back_to_categories)
                .add_systems(
                    Update,
                    super::initialize_route_layouts
                        .after(RouterScheduleSet::PublishSnapshots)
                        .before(PageNavigationSet::Published),
                )
                .add_systems(
                    Update,
                    super::sync_settings_navigation_layout.after(PageNavigationSet::Published),
                );
            for route in [R_SETTINGS, R_SETTINGS_GENERAL] {
                register_page_fixture(&mut app, route, super::build);
            }
            push_page_fixture(
                app.world_mut(),
                if from_index { R_SETTINGS } else { R_SETTINGS_GENERAL },
                PageArgs::new(),
            );
            settle_navigation(&mut app);
            let layout = app
                .world_mut()
                .query_filtered::<Entity, With<super::SettingsSceneRoot>>()
                .single(app.world())
                .unwrap();
            let general = app
                .world_mut()
                .query::<(Entity, &SettingsTabBtn)>()
                .iter(app.world())
                .find(|(_, button)| button.0 == SettingsTab::General)
                .unwrap()
                .0;
            app.world_mut().trigger(ui_widget::TapActivate { entity: general });
            settle_navigation(&mut app);
            let navigation = app.world().resource::<PageNavigationState>();
            assert_eq!(navigation.current().unwrap().route_id, R_SETTINGS_GENERAL);
            assert_eq!(navigation.depth(), if from_index { 2 } else { 1 });
            let pane = app
                .world_mut()
                .query_filtered::<&Node, With<super::SettingsCategoryPanel>>()
                .single(app.world())
                .unwrap();
            assert_eq!(pane.display, Display::None);
            app.world_mut().trigger(ui_widget::TapActivate { entity: general });
            settle_navigation(&mut app);
            assert_eq!(
                app.world().resource::<PageNavigationState>().depth(),
                if from_index { 2 } else { 1 }
            );
            app.insert_resource(super::ViewportSize::Large);
            app.update();
            assert_eq!(
                app.world().resource::<PageNavigationState>().depth(),
                if from_index { 2 } else { 1 }
            );
            let pane = app
                .world_mut()
                .query_filtered::<&Node, With<super::SettingsCategoryPanel>>()
                .single(app.world())
                .unwrap();
            assert_eq!(pane.display, Display::Flex);
            assert!(app.world().get_entity(layout).is_ok());
            app.insert_resource(super::ViewportSize::Compact);
            app.world_mut().trigger(super::SettingsBackToCategories);
            settle_navigation(&mut app);
            let navigation = app.world().resource::<PageNavigationState>();
            assert_eq!(navigation.current().unwrap().route_id, R_SETTINGS);
            assert_eq!(navigation.depth(), 1);
            let index = navigation.current().unwrap().instance().unwrap();
            assert!(
                app.world().get::<Children>(index).is_none(),
                "the category list does not mount General"
            );
            let pane = app
                .world_mut()
                .query_filtered::<&Node, With<super::SettingsCategoryPanel>>()
                .single(app.world())
                .unwrap();
            assert_eq!(pane.display, Display::Flex);
            assert!(app.world().get_entity(layout).is_ok());
            app.insert_resource(super::ViewportSize::Large);
            app.update();
            assert!(
                app.world().get::<Children>(index).is_some(),
                "the same index reveals General on wide screens"
            );
        }
    }

    #[test]
    fn settings_initial_tab_defaults_unknown_values_to_general() {
        for params in [PageArgs::new(), PageArgs::from([("tab", "unknown")])] {
            assert_eq!(initial_settings_tab(&params, false), SettingsTab::General);
        }
    }

    #[test]
    fn settings_initial_tab_accepts_network_deep_link() {
        assert_eq!(
            initial_settings_tab(&PageArgs::from([("tab", "network")]), false),
            SettingsTab::Network
        );
    }

    #[test]
    fn local_preview_ignores_peer_links_and_keeps_audio_outputs() {
        let mut app = settings_test_app();
        app.insert_resource(crate::FrontendStartupOptions {
            local_preview: true,
            ..default()
        });
        let world = app.world_mut();
        for tab in ["account", "network"] {
            let parent = world.spawn_empty().id();
            super::build(world, parent, &PageArgs::from([("tab", tab), ("dialog", "add")]));
            assert_eq!(*world.resource::<SettingsTab>(), SettingsTab::General);
        }
        let parent = world.spawn_empty().id();
        let icons = world.resource::<ResSvgIcons>().icons.clone();
        let initial = initial_settings_tab(&PageArgs::from([("tab", "audio")]), true);
        world.insert_resource(initial);
        build_settings_page(world, parent, icons, initial);
        app.update();
        let world = app.world_mut();
        let tabs = world
            .query::<&SettingsTabBtn>()
            .iter(world)
            .map(|button| button.0)
            .collect::<Vec<_>>();
        assert!(tabs.contains(&SettingsTab::General));
        assert!(!tabs.contains(&SettingsTab::Account));
        assert_eq!(world.query::<&super::audio::AudioDeviceList>().iter(world).count(), 1);
        let reloads = world.resource::<InitialReloads>();
        assert_eq!((reloads.network, reloads.commercial), (0, 0));
    }

    #[test]
    fn settings_initial_tab_audio_build_starts_audio_bootstrap() {
        let mut app = settings_test_app();
        app.insert_resource(super::ViewportSize::Medium);
        app.add_observer(
            |ev: On<super::ReloadAudioProjection>,
             states: Query<&super::AudioTabRefreshState>,
             mut reloads: ResMut<InitialReloads>| {
                let state = states
                    .get(ev.content_entity)
                    .expect("audio content exists before reload");
                assert!(matches!(state.phase, super::AudioProjectionPhase::Loading { .. }));
                reloads.audio += 1;
            },
        );
        let parent = app.world_mut().spawn_empty().id();
        let icons = app.world().resource::<ResSvgIcons>().icons.clone();
        let initial = initial_settings_tab(&PageArgs::from([("tab", "audio")]), false);
        assert_eq!(initial, SettingsTab::Audio);
        app.insert_resource(initial);
        build_settings_page(app.world_mut(), parent, icons, initial);
        app.update();
        let mut contents = app
            .world_mut()
            .query_filtered::<&super::AudioTabRefreshState, With<SettingsTabContent>>();
        assert!(matches!(
            contents.single(app.world()).expect("audio content").phase,
            super::AudioProjectionPhase::Loading { .. }
        ));
        let reloads = app.world().resource::<InitialReloads>();
        assert_eq!((reloads.network, reloads.commercial), (0, 0));
        assert_eq!(reloads.audio, 1);
        let mut outputs = app
            .world_mut()
            .query_filtered::<Entity, With<super::audio::AudioDeviceList>>();
        assert_eq!(outputs.iter(app.world()).count(), 1, "outputs mounts one device list");
    }

    #[test]
    fn mobile_settings_categories_have_no_selected_background_or_text() {
        use super::{ThemeTextColor, ViewportSize};
        let mut app = settings_test_app();
        app.insert_resource(ViewportSize::Compact);
        let parent = app.world_mut().spawn_empty().id();
        let icons = app.world().resource::<ResSvgIcons>().icons.clone();
        let initial = initial_settings_tab(&PageArgs::from([("tab", "network")]), false);
        app.insert_resource(initial);
        build_settings_page(app.world_mut(), parent, icons, initial);
        app.update();
        let mut tabs = app
            .world_mut()
            .query::<(Entity, &SettingsTabBtn, &ThemeBackgroundColor)>();
        let mut hierarchy = app.world_mut().query::<&Children>();
        let mut count = 0;
        for (entity, tab, background) in tabs.iter(app.world()) {
            count += 1;
            assert_eq!(
                background.0,
                if tab.0 == SettingsTab::Account {
                    tokens::BG_CARD
                } else {
                    tokens::BG_TRANSPARENT
                }
            );
            for child in hierarchy.query(app.world()).iter_descendants::<Children>(entity) {
                if let Some(color) = app.world().get::<ThemeTextColor>(child) {
                    // The frozen navigation keeps glyphs and account metadata
                    // muted; the category label retains primary, unselected ink.
                    let supporting = app.world().get::<bevy_resvg::prelude::UiSvg>(child).is_some()
                        || app.world().get::<super::SettingsAccountSummary>(child).is_some();
                    assert_eq!(
                        color.0,
                        if supporting {
                            tokens::TEXT_MUTED
                        } else {
                            tokens::TEXT_PRIMARY
                        }
                    );
                }
            }
        }
        assert_eq!(count, SettingsTab::all().len());
    }

    #[test]
    fn settings_initial_tab_network_build_uses_standalone_content_and_reload() {
        let mut app = settings_test_app();
        app.insert_resource(super::ViewportSize::Medium);
        let parent = app.world_mut().spawn_empty().id();
        super::build(app.world_mut(), parent, &PageArgs::from([("tab", "network")]));
        app.update();

        assert_eq!(*app.world().resource::<SettingsTab>(), SettingsTab::Network);
        let mut content = app
            .world_mut()
            .query_filtered::<&NetworkTabContentState, With<SettingsTabContent>>();
        assert_eq!(
            *content.single(app.world()).expect("one settings tab content"),
            NetworkTabContentState::Loading
        );
        let mut tabs = app.world_mut().query::<(&SettingsTabBtn, &ThemeBackgroundColor)>();
        assert_eq!(tabs.iter(app.world()).count(), 0);
        let reloads = app.world().resource::<InitialReloads>();
        assert_eq!((reloads.network, reloads.commercial), (1, 0));
    }

    #[test]
    fn settings_initial_account_build_activates_commercial_target_before_reload() {
        let mut app = settings_test_app();
        let parent = app.world_mut().spawn_empty().id();
        let icons = app.world().resource::<ResSvgIcons>().icons.clone();
        let initial = initial_settings_tab(&PageArgs::from([("tab", "account")]), false);
        app.world_mut().insert_resource(initial);

        build_settings_page(app.world_mut(), parent, icons, initial);
        app.update();

        let content_entity = app
            .world_mut()
            .query_filtered::<Entity, With<SettingsTabContent>>()
            .single(app.world())
            .expect("one settings tab content");
        let active = app
            .world()
            .resource::<ActiveCommercialAuthorizationTarget>()
            .active()
            .expect("initial account tab activates commercial target");
        assert_eq!(active.owner, content_entity);
        assert_eq!(
            active.surface,
            super::commercial_authorization::CommercialAuthorizationSurface::Settings
        );
        let reloads = app.world().resource::<InitialReloads>();
        assert_eq!((reloads.network, reloads.commercial), (0, 1));
    }

    #[test]
    fn settings_initial_tab_remote_host_release_retries_deferred_network_reload() {
        let mut app = settings_test_app();
        app.insert_resource(SettingsTab::Network)
            .init_resource::<ActiveRemoteClientsHost>();
        let guide = app.world_mut().spawn_empty().id();
        let generation = app
            .world_mut()
            .resource_mut::<ActiveRemoteClientsHost>()
            .try_activate(guide)
            .expect("guide host activates");
        app.world_mut()
            .entity_mut(guide)
            .insert(RemoteClientsHostOwner { generation });

        deactivate_remote_clients_host(app.world_mut(), guide);
        app.update();

        assert_eq!(app.world().resource::<InitialReloads>().network, 1);
        assert_eq!(app.world().resource::<ActiveRemoteClientsHost>().active(), None);
    }
}

// ─── 主入口 ─────────────────────────────────────────────────────────────────

fn initial_settings_tab(params: &PageArgs, local_preview: bool) -> SettingsTab {
    let tab = match params.raw("tab") {
        Some("general") => SettingsTab::General,
        Some("network") => SettingsTab::Network,
        Some("audio") => SettingsTab::Audio,
        Some("theme") => SettingsTab::Theme,
        Some("data") => SettingsTab::Data,
        Some("about") => SettingsTab::About,
        Some("account") => SettingsTab::Account,
        _ => SettingsTab::General,
    };
    if tab.available(local_preview) {
        tab
    } else {
        SettingsTab::General
    }
}

pub fn build(world: &mut World, parent: Entity, params: &PageArgs) -> Entity {
    let initial = initial_settings_tab(params, crate::local_preview(world));
    world.insert_resource(initial);
    if initial == SettingsTab::Data && params.raw("view") == Some("cache") {
        return super::music::cache::build_settings(world, parent);
    }
    let content = world
        .spawn((
            ChildOf(parent),
            SettingsPage,
            SettingsCategoryContent(initial),
            SettingsTabContent,
            settings_content_node(),
            Name::new("settings_tab_content"),
        ))
        .id();
    // On narrow screens the index is just the category list. Opening a
    // category mounts its own route, so don't construct a hidden General page.
    if world
        .get::<PageMount>(parent)
        .is_some_and(|mount| mount.route == R_SETTINGS)
        && world
            .get_resource::<ViewportSize>()
            .is_some_and(|size| *size < ViewportSize::Medium)
    {
        return content;
    }
    initialize_category_content(world, content, initial);
    if params.raw("dialog") == Some("add") && initial == SettingsTab::Network {
        world.commands().trigger(network::OpenAddDeviceDialog::default());
    }
    content
}

#[derive(Component)]
struct SettingsCategoryContent(SettingsTab);
#[derive(Component)]
struct SettingsLayoutReady;
#[derive(Component, Default, Clone)]
struct SettingsContentOutlet;

/// The outlet exists during Router preparation, before business initialization.
pub(crate) fn route_layout_scene() -> impl Scene {
    let layout = Node::default();
    let categories = Node::default();
    let category_scroll = RouteScroll::new("categories");
    let detail = Node::default();
    let detail_header = Node::default();
    let content = Node::default();
    bsn! {
        #settings_root SettingsSceneRoot Node {
            width: Val::Percent(100.0),
            min_width: Val::ZERO,
            height: Val::Percent(100.0),
            display: Display::Flex,
            flex_direction: FlexDirection::Column,
            overflow: Overflow::clip(),
        } Children [
            #settings_layout SettingsLayout layout Children [
                #settings_categories SettingsCategoryPanel categories category_scroll
                --
                #settings_detail SettingsDetailPanel detail Children [
                    #settings_detail_header SettingsDetailHeader detail_header
                    --
                    #settings_content SettingsContentOutlet DefaultOutlet content
                ]
            ]
        ]
    }
}

fn settings_scene_descendant<T: Component>(world: &World, root: Entity) -> Option<Entity> {
    if world.get::<T>(root).is_some() {
        return Some(root);
    }
    world
        .get::<Children>(root)?
        .iter()
        .find_map(|child| settings_scene_descendant::<T>(world, child))
}

#[derive(SystemParam)]
pub(crate) struct SettingsRouteQueries<'w, 's> {
    inputs: RouteQueries<'w, 's>,
    layouts: Query<'w, 's, (Entity, Has<SettingsLayoutReady>), With<SettingsSceneRoot>>,
    contents: Query<'w, 's, (Entity, &'static SettingsCategoryContent, Has<SettingsTabContent>)>,
}

pub(crate) fn initialize_route_layouts(queries: SettingsRouteQueries, mut commands: Commands) {
    let routes = queries.inputs.read();
    let pending: Vec<_> = queries
        .layouts
        .iter()
        .filter(|(_, ready)| !ready)
        .filter_map(|(entity, _)| {
            routes
                .current(entity)
                .map(|input| (entity, PageArgs::from_location(input.location())))
        })
        .collect();
    let activity: Vec<_> = queries
        .contents
        .iter()
        .filter_map(|(entity, category, marked)| {
            let active = routes.is_active(entity);
            (active != marked).then_some((entity, active, category.0))
        })
        .collect();
    drop(routes);
    if pending.is_empty() && activity.is_empty() {
        return;
    }
    // The chained navigation systems flush this command before page mounting.
    // Idle frames only read the route projection without exclusive World access.
    commands.queue(move |world: &mut World| {
        for (entity, active, tab) in activity {
            if active {
                world.entity_mut(entity).insert(SettingsTabContent);
                world.insert_resource(tab);
                if tab == SettingsTab::Data {
                    data::refresh_retained(world, entity);
                }
            } else {
                world.entity_mut(entity).remove::<SettingsTabContent>();
                deactivate_commercial_authorization_target(world, entity);
                deactivate_remote_clients_host(world, entity);
            }
        }
        for (root, args) in pending {
            prepare_layout(world, root, &args);
        }
    });
}

fn prepare_layout(world: &mut World, root: Entity, args: &PageArgs) {
    if world.get::<SettingsSceneRoot>(root).is_none() || world.get::<SettingsLayoutReady>(root).is_some() {
        return;
    }
    let tab = initial_settings_tab(args, crate::local_preview(world));
    let icons = world.resource::<ResSvgIcons>().icons.clone();
    populate_settings_layout(world, root, icons, tab);
    world.entity_mut(root).insert(SettingsLayoutReady);
}

fn populate_settings_layout(world: &mut World, root: Entity, icons: SvgIconsArc, selected_tab: SettingsTab) {
    let i18n = world.resource::<crate::i18n::I18n>().clone();
    let Some(categories) = settings_scene_descendant::<SettingsCategoryPanel>(world, root) else {
        error!("scene-created settings category panel is missing");
        return;
    };
    let Some(detail_header) = settings_scene_descendant::<SettingsDetailHeader>(world, root) else {
        error!("scene-created settings detail header is missing");
        return;
    };

    world.entity_mut(root).insert(Name::new("settings_scene_root"));
    let mobile = world
        .get_resource::<ViewportSize>()
        .is_some_and(|bp| *bp < ViewportSize::Medium);
    let local_preview = crate::local_preview(world);
    let summary = account_summary(world.get_resource::<CommercialAuthorizationUiState>(), &i18n);
    world.entity_mut(categories).insert((
        Name::new("settings_categories"),
        ZIndex(1),
        crate::ui::viewport::ViewportWidthLayout(|node, width, viewport| {
            node.margin.left = Val::Px(if viewport < ViewportSize::Medium {
                0.0
            } else {
                crate::ui::layout::ordinary_page_inset(width, viewport) - 4.0
            });
        }),
        crate::ui::layout::ShellScrollEnd(16.0),
        Children::spawn(SpawnWith({
            let icons = icons.clone();
            let i18n = i18n.clone();
            move |children: &mut RelatedSpawner<ChildOf>| {
                for &tab in SettingsTab::all() {
                    if !tab.available(local_preview) {
                        continue;
                    }
                    children.spawn(tab_btn_bundle(
                        tab,
                        tab == selected_tab,
                        mobile,
                        icons.clone(),
                        &i18n,
                        summary.clone(),
                    ));
                }
                children.spawn(exit_app_row(icons.power(), &i18n, mobile));
            }
        })),
    ));
    world.entity_mut(detail_header).insert((
        Name::new("settings_detail_header"),
        crate::ui::viewport::ViewportWidthLayout(|node, width, viewport| {
            apply_settings_detail_insets(node, width, viewport, 12.0);
        }),
        Children::spawn(SpawnWith({
            let icons = icons.clone();
            let i18n = i18n.clone();
            move |children: &mut RelatedSpawner<ChildOf>| {
                children.spawn((
                    Name::new("settings_detail_back"),
                    ui_widget::design_system::icon_button_root(
                        i18n.t("library-detail-back"),
                        ui_widget::design_system::ButtonKind::Ghost,
                    ),
                    Node::default(),
                    SettingsDetailBack,
                    children![ui_widget::design_system::button_icon(icons.chevron_left())],
                    observe(|_ev: On<TapActivate>, mut commands: Commands| {
                        commands.trigger(SettingsBackToCategories);
                    }),
                ));
                children.spawn((
                    SettingsDetailTitle,
                    Text::new(selected_tab.label(&i18n)),
                    TextFont {
                        font_size: bevy::text::FontSize::Px(22.0),
                        weight: bevy::text::FontWeight::SEMIBOLD,
                        ..default()
                    },
                    ThemeTextColor(tokens::TEXT_PRIMARY),
                ));
            }
        })),
    ));
}

fn mount_category_body(world: &mut World, content: Entity, body: impl Bundle) {
    world.entity_mut(content).with_children(|children| {
        let inner = children.spawn(body).id();
        children.spawn(ui_widget::scrollbar(inner));
    });
}

// Each category has its own route owner. Only create the state and request
// needed by that category, and mount synchronous content without a spinner.
fn initialize_category_content(world: &mut World, content: Entity, tab: SettingsTab) {
    let i18n = world.resource::<crate::i18n::I18n>().clone();
    let icons = world.resource::<ResSvgIcons>().icons.clone();
    match tab {
        SettingsTab::General => mount_category_body(world, content, general_tab_content(&i18n, icons)),
        SettingsTab::Theme => {
            let choice = world
                .get_resource::<theme::Appearance>()
                .map_or_else(theme::Choice::default, |appearance| appearance.choice);
            mount_category_body(world, content, theme_tab_content(i18n, icons, choice));
        }
        SettingsTab::About => {
            let local_preview = crate::local_preview(world);
            mount_category_body(world, content, about_tab_content(icons, i18n, local_preview));
        }
        SettingsTab::Audio => {
            let mut state = AudioTabRefreshState::default();
            let ticket = state.begin_bootstrap();
            world.entity_mut(content).insert(state);
            mount_category_body(world, content, audio_tab_content(i18n));
            world.commands().trigger(ReloadAudioProjection {
                content_entity: content,
                ticket,
            });
        }
        SettingsTab::Network => {
            world
                .entity_mut(content)
                .insert((
                    NetworkTabRefreshState {
                        token: Uuid::now_v7(),
                        in_flight: None,
                        local_read: None,
                        dirty: false,
                        confirmed_clients: None,
                    },
                    PendingReads::default(),
                    NetworkTabContentState::Loading,
                ))
                .with_child(settings_tab_loading_content(i18n));
            world.commands().trigger(ReloadNetworkTab { preserve_ready: false });
        }
        SettingsTab::Account => {
            activate_commercial_authorization_target(
                world,
                content,
                commercial_authorization::CommercialAuthorizationSurface::Settings,
            );
            render_commercial_authorization_content(world);
            world.commands().trigger(ReloadCommercialAuthorization::cached());
        }
        SettingsTab::Data => {
            world.entity_mut(content).with_child(settings_tab_loading_content(i18n));
            world.commands().trigger(AsyncTask::spawn(async move |ivk| {
                let stats = ivk.get_db_stats().await?;
                let mut cq = CommandQueue::default();
                cq.push(move |world: &mut World| {
                    if world
                        .get::<SettingsCategoryContent>(content)
                        .is_some_and(|category| category.0 == SettingsTab::Data)
                    {
                        let i18n = world.resource::<crate::i18n::I18n>().clone();
                        world.entity_mut(content).despawn_children();
                        mount_category_body(world, content, data_tab_content(stats, icons, i18n));
                    }
                });
                Ok(cq)
            }));
        }
    }
}

#[cfg(test)]
fn build_settings_page(world: &mut World, parent: Entity, icons: SvgIconsArc, initial: SettingsTab) {
    let root = world
        .spawn_scene(route_layout_scene())
        .expect("settings scene has no external assets")
        .id();
    world.entity_mut(root).insert(ChildOf(parent));
    populate_settings_layout(world, root, icons, initial);
    let outlet = settings_scene_descendant::<SettingsContentOutlet>(world, root).expect("declared settings outlet");
    let content = world
        .spawn((ChildOf(outlet), SettingsTabContent, settings_content_node()))
        .id();
    initialize_category_content(world, content, initial);
}

fn exit_app_row(icon: bevy_resvg::prelude::UiSvg, i18n: &crate::i18n::I18n, mobile: bool) -> impl Bundle {
    let (button, hovered, tab, mut classes) = ui_widget::design_system::button_root(ButtonKind::Ghost);
    classes.add("settings-exit-app");
    (
        Name::new("settings_exit_app"),
        button,
        hovered,
        tab,
        classes,
        settings_category_button_node(mobile, false, false),
        crate::ui::viewport::WidthLayout(|node, viewport| {
            *node = settings_category_button_node(viewport < ViewportSize::Medium, false, false);
        }),
        observe(on_exit_app),
        children![
            ui_widget::design_system::button_icon(icon),
            ui_widget::design_system::button_label(i18n.t("settings-exit-app")),
        ],
    )
}

fn on_exit_app(
    _ev: On<TapActivate>,
    mut commands: Commands,
    exit: Option<Res<crate::host_exit::ExitControl>>,
    state: Res<State<crate::lifecycle::GuiLifecycleState>>,
) {
    if !crate::lifecycle::request_host_exit(exit.as_deref(), Some(&state)) {
        commands.trigger(crate::lifecycle::AppLifecycleChanged {
            lifecycle: lianyin_share::structs::lifecycle::AppLifecycle::ShuttingDown,
        });
    }
}

fn account_summary(state: Option<&CommercialAuthorizationUiState>, i18n: &crate::i18n::I18n) -> String {
    use lianyin_share::structs::commercial_authorization::CommercialSessionView;
    let Some(state) = state else {
        return String::new();
    };
    let Some(view) = state.view() else {
        return String::new();
    };
    let session = i18n.t(
        if state.phase() == commercial_authorization::CommercialAuthorizationUiPhase::LoginPending {
            "settings-commercial-title-login-pending"
        } else {
            match view.session {
                CommercialSessionView::SignedIn => "settings-commercial-account-signed-in",
                CommercialSessionView::SignedOut => "settings-commercial-account-signed-out",
            }
        },
    );
    if view.current_device_enabled {
        format!("{session} · {}", i18n.t("settings-commercial-title-signed-out-active"))
    } else {
        session
    }
}

fn sync_settings_account_summary(
    state: Res<CommercialAuthorizationUiState>,
    i18n: Res<crate::i18n::I18n>,
    mut summaries: Query<&mut Text, With<SettingsAccountSummary>>,
) {
    if let Ok(mut text) = summaries.single_mut() {
        text.set_if_neq(Text::new(account_summary(Some(&state), &i18n)));
    }
}

fn tab_btn_bundle(
    tab: SettingsTab,
    active: bool,
    mobile: bool,
    icons: SvgIconsArc,
    i18n: &crate::i18n::I18n,
    summary: String,
) -> impl Bundle {
    let active = active && !mobile;
    let bg = if active {
        ThemeBackgroundColor(tokens::ACCENT_DIM)
    } else if tab == SettingsTab::Account {
        ThemeBackgroundColor(tokens::BG_CARD)
    } else {
        ThemeBackgroundColor(tokens::BG_TRANSPARENT)
    };
    let tc = if active {
        tokens::ACCENT
    } else if mobile {
        tokens::TEXT_PRIMARY
    } else {
        tokens::TEXT_SECONDARY
    };

    let icon = match tab {
        SettingsTab::Account => icons.user_round(),
        SettingsTab::General => icons.sliders_horizontal(),
        SettingsTab::Theme => icons.palette(),
        SettingsTab::Audio => icons.audio_lines(),
        SettingsTab::Network => icons.wifi(),
        SettingsTab::Data => icons.hard_drive(),
        SettingsTab::About => icons.info(),
    };
    let label = tab.label(i18n);

    (
        SettingsTabBtn(tab),
        Button,
        settings_category_button_node(mobile, false, tab == SettingsTab::Account),
        bg,
        ThemeBorderColor(tokens::BORDER),
        children![
            (
                Node {
                    width: Val::Px(if tab == SettingsTab::Account { 40.0 } else { 20.0 }),
                    height: Val::Px(if tab == SettingsTab::Account { 40.0 } else { 20.0 }),
                    align_items: AlignItems::Center,
                    justify_content: JustifyContent::Center,
                    flex_shrink: 0.0,
                    border_radius: BorderRadius::MAX,
                    ..default()
                },
                ThemeBackgroundColor(if tab == SettingsTab::Account {
                    tokens::BG_TERTIARY
                } else {
                    tokens::BG_TRANSPARENT
                }),
                children![(
                    icon,
                    Node {
                        width: Val::Px(if tab == SettingsTab::Account { 24.0 } else { 19.0 }),
                        height: Val::Px(if tab == SettingsTab::Account { 24.0 } else { 19.0 }),
                        ..default()
                    },
                    SettingsCategoryInk { tab, muted: true },
                    ThemeTextColor(if active { tokens::ACCENT } else { tokens::TEXT_MUTED })
                )],
            ),
            (
                Node {
                    flex_grow: 1.0,
                    min_width: Val::ZERO,
                    flex_direction: FlexDirection::Column,
                    row_gap: Val::Px(2.0),
                    ..default()
                },
                ThemeTextColor(tc.clone()),
                Children::spawn(SpawnWith(move |copy: &mut ChildSpawner| {
                    copy.spawn((
                        Text::new(label),
                        ui_widget::ui_text_font(if tab == SettingsTab::Account { 15.0 } else { 13.0 })
                            .with_font_weight(if tab == SettingsTab::Account {
                                bevy::text::FontWeight(650)
                            } else if active {
                                bevy::text::FontWeight::SEMIBOLD
                            } else {
                                bevy::text::FontWeight::NORMAL
                            }),
                        SettingsCategoryInk { tab, muted: false },
                        ThemeTextColor(if active { tokens::ACCENT } else { tokens::TEXT_PRIMARY }),
                    ));
                    if tab == SettingsTab::Account {
                        copy.spawn((
                            SettingsAccountSummary,
                            Text::new(summary),
                            ui_widget::ui_text_font(12.0),
                            ThemeTextColor(tokens::TEXT_MUTED),
                        ));
                    }
                })),
            ),
            (
                SettingsCategoryChevron(tab == SettingsTab::Account),
                SettingsCategoryInk { tab, muted: true },
                icons.chevron_right(),
                Node {
                    width: Val::Px(16.0),
                    height: Val::Px(16.0),
                    ..default()
                },
                ThemeTextColor(if active { tokens::ACCENT } else { tokens::TEXT_MUTED }),
            )
        ],
        observe(move |_ev: On<TapActivate>, mut commands: Commands| {
            commands.trigger(OpenSettingsCategory(tab));
        }),
    )
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct SettingsNavigationProjection {
    categories_visible: bool,
    detail_visible: bool,
    detail_header_visible: bool,
    category_width: f32,
    layout_gap: f32,
}

fn settings_navigation_projection(breakpoint: ViewportSize, pane: SettingsMobilePane) -> SettingsNavigationProjection {
    let mobile = breakpoint < ViewportSize::Medium;
    SettingsNavigationProjection {
        categories_visible: !mobile || pane == SettingsMobilePane::Categories,
        detail_visible: !mobile || pane == SettingsMobilePane::Detail,
        detail_header_visible: !mobile || pane == SettingsMobilePane::Detail,
        category_width: if mobile {
            100.0
        } else if breakpoint == ViewportSize::Medium {
            192.0
        } else if breakpoint == ViewportSize::Wide {
            216.0
        } else {
            240.0
        },
        layout_gap: if breakpoint < ViewportSize::Large {
            20.0
        } else if breakpoint < ViewportSize::UltraWide {
            24.0
        } else {
            28.0
        },
    }
}

fn settings_layout_node(projection: SettingsNavigationProjection, mobile: bool) -> Node {
    Node {
        width: Val::Percent(100.0),
        align_self: AlignSelf::Center,
        flex_grow: 1.0,
        min_height: Val::Px(0.0),
        display: Display::Flex,
        flex_direction: if mobile {
            FlexDirection::Column
        } else {
            FlexDirection::Row
        },
        column_gap: Val::Px(projection.layout_gap),
        padding: if mobile {
            UiRect::new(
                Val::Px(if projection.categories_visible { 16.0 } else { 0.0 }),
                Val::Px(if projection.categories_visible { 16.0 } else { 0.0 }),
                Val::Px(if projection.categories_visible { 16.0 } else { 0.0 }),
                Val::ZERO,
            )
        } else {
            UiRect::top(Val::Px(24.0))
        },
        overflow: Overflow::clip(),
        ..default()
    }
}

fn settings_category_panel_node(projection: SettingsNavigationProjection, mobile: bool) -> Node {
    Node {
        width: if mobile {
            Val::Percent(projection.category_width)
        } else {
            Val::Px(projection.category_width)
        },
        min_width: if mobile {
            Val::Auto
        } else {
            Val::Px(projection.category_width)
        },
        max_width: if mobile {
            Val::Auto
        } else {
            Val::Px(projection.category_width)
        },
        height: Val::Percent(100.0),
        display: if projection.categories_visible {
            Display::Flex
        } else {
            Display::None
        },
        flex_direction: FlexDirection::Column,
        row_gap: Val::ZERO,
        padding: UiRect::new(Val::Px(4.0), Val::Px(4.0), Val::ZERO, Val::Px(12.0)),
        overflow: Overflow::scroll_y(),
        flex_shrink: 0.0,
        ..default()
    }
}

fn settings_detail_panel_node(projection: SettingsNavigationProjection, mobile: bool) -> Node {
    Node {
        min_width: Val::Px(0.0),
        min_height: Val::Px(0.0),
        width: Val::Percent(100.0),
        height: if mobile { Val::Percent(100.0) } else { Val::Auto },
        position_type: if mobile {
            PositionType::Relative
        } else {
            PositionType::Absolute
        },
        top: Val::Px(if mobile { 0.0 } else { 24.0 }),
        bottom: Val::ZERO,
        display: if projection.detail_visible {
            Display::Flex
        } else {
            Display::None
        },
        flex_direction: FlexDirection::Column,
        flex_grow: 1.0,
        overflow: Overflow::clip(),
        ..default()
    }
}

fn settings_detail_header_node(visible: bool, mobile: bool) -> Node {
    Node {
        padding: UiRect::horizontal(Val::Px(if mobile { 12.0 } else { 24.0 })),
        width: Val::Percent(100.0),
        display: if visible { Display::Flex } else { Display::None },
        flex_direction: FlexDirection::Row,
        align_items: AlignItems::Center,
        column_gap: Val::Px(12.0),
        min_height: Val::Px(48.0),
        flex_shrink: 0.0,
        ..default()
    }
}

fn settings_content_node() -> Node {
    Node {
        width: Val::Percent(100.0),
        min_width: Val::ZERO,
        height: Val::Percent(100.0),
        flex_grow: 1.0,
        min_height: Val::Px(0.0),
        display: Display::Flex,
        overflow: Overflow::clip(),
        ..default()
    }
}

pub(super) fn apply_settings_detail_insets(node: &mut Node, width: f32, viewport: ViewportSize, mobile_inset: f32) {
    let (left, right) = if viewport < ViewportSize::Medium {
        (mobile_inset, mobile_inset)
    } else {
        let inset = crate::ui::layout::ordinary_page_inset(width, viewport);
        let projection = settings_navigation_projection(viewport, SettingsMobilePane::Detail);
        (inset + projection.category_width + projection.layout_gap, inset)
    };
    node.padding.left = Val::Px(left);
    node.padding.right = Val::Px(right);
}

fn settings_preferences_body(section_gap: f32) -> impl Bundle {
    (
        Node {
            flex_direction: FlexDirection::Column,
            width: Val::Percent(100.0),
            height: Val::Percent(100.0),
            row_gap: Val::Px(section_gap),
            overflow: Overflow::scroll_y(),
            ..default()
        },
        crate::ui::viewport::ViewportWidthLayout(|node, width, viewport| {
            apply_settings_detail_insets(node, width, viewport, 16.0);
            node.padding.top = Val::Px(if viewport < ViewportSize::Medium { 8.0 } else { 12.0 });
        }),
        ui_widget::EnhancedScroll,
        ScrollPosition::default(),
        crate::ui::layout::ShellScrollEnd(16.0),
    )
}

fn settings_category_button_node(mobile: bool, _narrow_desktop: bool, account: bool) -> Node {
    let horizontal_padding = if account || !mobile { 12.0 } else { 8.0 };
    Node {
        width: Val::Percent(100.0),
        min_height: Val::Px(if account {
            78.0
        } else if mobile {
            54.0
        } else {
            44.0
        }),
        display: Display::Flex,
        flex_direction: FlexDirection::Row,
        align_items: AlignItems::Center,
        column_gap: Val::Px(12.0),
        padding: UiRect::axes(
            Val::Px(horizontal_padding),
            Val::Px(if account || mobile { 12.0 } else { 8.0 }),
        ),
        margin: UiRect::bottom(Val::Px(if account { 12.0 } else { 0.0 })),
        border_radius: BorderRadius::all(Val::Px(if account { 12.0 } else { 8.0 })),
        flex_shrink: 0.0,
        ..default()
    }
}

fn sync_settings_navigation_layout(
    breakpoint: Res<ViewportSize>,
    navigation: Option<Res<PageNavigationState>>,
    tab: Option<Res<SettingsTab>>,
    mut nodes: Query<
        (
            &mut Node,
            Has<SettingsLayout>,
            Has<SettingsCategoryPanel>,
            Has<SettingsDetailPanel>,
            Has<SettingsDetailHeader>,
            Has<SettingsDetailBack>,
            Has<SettingsContentOutlet>,
            Option<&SettingsTabBtn>,
            Option<&SettingsCategoryChevron>,
        ),
        Or<(
            With<SettingsLayout>,
            With<SettingsCategoryPanel>,
            With<SettingsDetailPanel>,
            With<SettingsDetailHeader>,
            With<SettingsDetailBack>,
            With<SettingsContentOutlet>,
            With<SettingsTabBtn>,
            With<SettingsCategoryChevron>,
        )>,
    >,
    new_layout: Query<(), Added<SettingsSceneRoot>>,
    mut titles: Query<&mut Text, With<SettingsDetailTitle>>,
    backgrounds: Query<(Entity, &SettingsTabBtn, &ThemeBackgroundColor)>,
    text_colors: Query<(Entity, &SettingsCategoryInk, &ThemeTextColor)>,
    mut label_fonts: Query<(&SettingsCategoryInk, &mut TextFont), With<Text>>,
    mut commands: Commands,
    i18n: Res<crate::i18n::I18n>,
) {
    let Some(navigation) = navigation else {
        return;
    };
    if nodes.is_empty()
        || (!breakpoint.is_changed()
            && !tab.as_ref().is_some_and(|tab| tab.is_changed())
            && !navigation.is_changed()
            && new_layout.is_empty())
    {
        return;
    }
    let mobile = *breakpoint < ViewportSize::Medium;
    let Some(current) = navigation.current() else {
        return;
    };
    let detail =
        current.route_id != R_SETTINGS && crate::router_setup::page_parent(&current.route_id) == Some(R_SETTINGS);
    if !detail && current.route_id != R_SETTINGS {
        return;
    }
    if !mobile
        && !detail
        && let Some(content) = current.instance()
    {
        commands.queue(move |world: &mut World| {
            if world.get::<SettingsTabContent>(content).is_some() && world.get::<Children>(content).is_none() {
                initialize_category_content(world, content, SettingsTab::General);
            }
        });
    }
    let pane = if detail {
        SettingsMobilePane::Detail
    } else {
        SettingsMobilePane::Categories
    };
    let tab = if detail {
        tab.as_deref().copied().unwrap_or(SettingsTab::General)
    } else {
        SettingsTab::General
    };
    let projection = settings_navigation_projection(*breakpoint, pane);
    let cache = detail && tab == SettingsTab::Data && current.params.raw("view") == Some("cache");
    for (mut node, layout, categories, detail, detail_header, back, content, button, chevron) in &mut nodes {
        if back {
            let display = if mobile || cache { Display::Flex } else { Display::None };
            if node.display != display {
                node.display = display;
            }
            continue;
        }
        let desired = if layout {
            settings_layout_node(projection, mobile)
        } else if categories {
            let mut panel = settings_category_panel_node(projection, mobile);
            panel.padding.bottom = node.padding.bottom;
            panel
        } else if detail {
            settings_detail_panel_node(projection, mobile)
        } else if detail_header {
            settings_detail_header_node(projection.detail_header_visible, mobile)
        } else if content {
            settings_content_node()
        } else if let Some(button) = button {
            settings_category_button_node(
                mobile,
                *breakpoint >= ViewportSize::Medium && *breakpoint < ViewportSize::Large,
                button.0 == SettingsTab::Account,
            )
        } else if let Some(chevron) = chevron {
            Node {
                width: Val::Px(16.0),
                height: Val::Px(16.0),
                display: if mobile || chevron.0 {
                    Display::Flex
                } else {
                    Display::None
                },
                flex_shrink: 0.0,
                ..default()
            }
        } else {
            continue;
        };
        if *node != desired {
            *node = desired;
        }
    }

    let title = if cache {
        i18n.t("settings-data-audio-cache")
    } else {
        tab.label(&i18n)
    };
    for mut text in &mut titles {
        if text.0 != title {
            text.0.clone_from(&title);
        }
    }
    for (entity, button, background) in &backgrounds {
        let desired = if button.0 == tab && !mobile {
            tokens::ACCENT_DIM
        } else if button.0 == SettingsTab::Account {
            tokens::BG_CARD
        } else {
            tokens::BG_TRANSPARENT
        };
        if background.0 != desired {
            commands.entity(entity).insert(ThemeBackgroundColor(desired));
        }
    }
    for (entity, ink, color) in &text_colors {
        let desired = if ink.tab == tab && !mobile {
            tokens::ACCENT
        } else if ink.muted {
            tokens::TEXT_MUTED
        } else {
            tokens::TEXT_PRIMARY
        };
        if color.0 != desired {
            commands.entity(entity).insert(ThemeTextColor(desired));
        }
    }
    for (ink, mut font) in &mut label_fonts {
        let weight = if ink.tab == SettingsTab::Account {
            bevy::text::FontWeight(650)
        } else if ink.tab == tab && !mobile {
            bevy::text::FontWeight::SEMIBOLD
        } else {
            bevy::text::FontWeight::NORMAL
        };
        if font.weight != weight {
            font.weight = weight;
        }
    }
}

async fn fetch_audio_tab_payload<T: InvokeSenderTrait>(
    ivk: &T,
) -> anyhow::Result<(
    lianyin_share::EndpointId,
    Vec<ZoneInfo>,
    Vec<AudioDeviceInfoSerializable>,
)> {
    let zones = ivk.get_all_zones().await?;
    let devices = ivk.get_output_devices().await?;
    info!(
        count = devices.len(),
        "Settings Audio: fetched output devices for audio payload refresh"
    );
    let viewer = ivk.get_local_identity().await?.public_key.parse()?;
    Ok((viewer, zones, devices))
}

fn apply_audio_tab_payload(
    viewer: lianyin_share::EndpointId,
    world: &mut World,
    content_entity: Entity,
    zones: Vec<ZoneInfo>,
    devices: Vec<AudioDeviceInfoSerializable>,
) {
    for placeholder in audio_loading_placeholders(world, content_entity) {
        world.despawn(placeholder);
    }
    world
        .entity_mut(content_entity)
        .insert(crate::ui::widget::zone_members::ZoneOutputNames {
            viewer,
            names: HashMap::new(),
        });
    replace_audio_device_list_projection(viewer, world, devices);
    refresh_output_zone_relations(world, &zones);
}

fn audio_loading_placeholders(world: &mut World, content: Entity) -> Vec<Entity> {
    let mut children = world.query::<&Children>();
    children
        .query(world)
        .iter_descendants::<Children>(content)
        .filter(|&child| world.get::<SettingsLoading>(child).is_some())
        .collect()
}

#[derive(Component)]
struct SettingsLoading;

fn settings_tab_loading_content(i18n: crate::i18n::I18n) -> impl Bundle {
    (
        SettingsLoading,
        Name::new("settings_tab_loading"),
        Node {
            flex_direction: FlexDirection::Column,
            width: Val::Percent(100.0),
            height: Val::Percent(100.0),
            align_items: AlignItems::Center,
            justify_content: JustifyContent::Center,
            ..default()
        },
        children![(
            Text::new(i18n.t("loading")),
            TextFont {
                font_size: bevy::text::FontSize::Px(14.0),
                ..default()
            },
            ThemeTextColor(tokens::TEXT_MUTED),
        )],
    )
}

fn on_reload_network_tab(
    ev: On<ReloadNetworkTab>,
    mut commands: Commands,
    tab_res: Option<Res<SettingsTab>>,
    mut tab_content: Query<
        (Entity, &mut NetworkTabRefreshState, &mut NetworkTabContentState),
        With<SettingsTabContent>,
    >,
    icons: Res<ResSvgIcons>,
    mut active_host: ResMut<ActiveRemoteClientsHost>,
    host_owners: Query<&network::RemoteClientsHostOwner>,
    source: Option<Res<DisplayInvalidation>>,
) {
    if !matches!(tab_res.as_deref(), Some(SettingsTab::Network)) {
        return;
    }

    let Ok((content_entity, mut refresh_state, mut content_state)) = tab_content.single_mut() else {
        return;
    };
    let host_generation = match active_host.active() {
        Some((owner, generation)) if owner == content_entity => generation,
        Some((owner, generation))
            if host_owners
                .get(owner)
                .is_ok_and(|marker| marker.generation == generation) =>
        {
            return;
        }
        Some((owner, _)) => {
            active_host.deactivate_owner(owner);
            let Some(generation) = active_host.try_activate(content_entity) else {
                return;
            };
            generation
        }
        None => {
            let Some(generation) = active_host.try_activate(content_entity) else {
                return;
            };
            generation
        }
    };
    commands.entity(content_entity).insert(network::RemoteClientsHostOwner {
        generation: host_generation,
    });

    if refresh_state.in_flight.is_some() {
        refresh_state.token = Uuid::now_v7();
        refresh_state.dirty = true;
        return;
    }
    let preserve_current_content = *content_state == NetworkTabContentState::Ready
        || (ev.preserve_ready && *content_state == NetworkTabContentState::Error);
    let token = Uuid::now_v7();
    refresh_state.token = token;
    refresh_state.in_flight = Some(token);
    refresh_state.dirty = false;
    let (confirmed_clients, cached_read) = refresh_state
        .confirmed_clients
        .take()
        .filter(|(_, proof)| proof.is_current())
        .unzip();
    let read = cached_read.unwrap_or_else(|| {
        source
            .as_deref()
            .map(DisplayInvalidation::client_read)
            .unwrap_or_default()
    });

    if !preserve_current_content {
        *content_state = NetworkTabContentState::Loading;
    }
    let icons = icons.icons.clone();
    let read_local = refresh_state
        .local_read
        .is_none_or(|(generation, _)| generation != host_generation);
    if read_local {
        refresh_state.local_read = Some((host_generation, token));
    }
    commands.queue(move |world: &mut World| {
        if !network_read_owner_is_current(world, content_entity, host_generation) {
            return;
        }
        network::mount_network_surface(world, content_entity, icons.clone());
        let confirmed_clients = confirmed_clients.or_else(|| {
            world
                .get_resource::<crate::emit_handler::FrontendNetworkRefreshState>()?
                .shared_clients()
                .cloned()
        });
        let pending_read = world
            .get::<PendingReads>(content_entity)
            .map(|reads| reads.current(content_entity));
        world.commands().trigger(reload_network_tab_task(
            content_entity,
            host_generation,
            token,
            preserve_current_content,
            icons.clone(),
            confirmed_clients,
            read,
            pending_read,
        ));
        if read_local {
            world
                .commands()
                .trigger(reload_network_local_task(content_entity, host_generation, token, icons));
        }
    });
}

fn network_read_owner_is_current(world: &World, owner: Entity, generation: u64) -> bool {
    matches!(world.get_resource::<SettingsTab>(), Some(SettingsTab::Network))
        && world
            .get_resource::<ActiveRemoteClientsHost>()
            .is_some_and(|active| active.matches(owner, generation))
}

fn reload_network_local_task(owner: Entity, generation: u64, token: Uuid, icons: SvgIconsArc) -> AsyncTask {
    AsyncTask::spawn(async move |ivk| {
        let (local, policy, settings) = tokio::join!(
            ivk.get_local_identity(),
            ivk.get_network_policy(),
            ivk.get_backend_settings(),
        );
        let policy = policy.map(|result| result.policy).unwrap_or_default();
        let settings = settings
            .inspect_err(|error| warn!(%error, "Network preferences unavailable"))
            .ok();
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            let Some(mut state) = world.get_mut::<NetworkTabRefreshState>(owner) else {
                return;
            };
            if state.local_read != Some((generation, token)) {
                return;
            }
            state.local_read = None;
            if !network_read_owner_is_current(world, owner, generation) {
                return;
            }
            let i18n = world.resource::<crate::i18n::I18n>().clone();
            network::patch_network_local(
                world,
                owner,
                local.as_ref().ok(),
                &policy,
                settings.as_ref(),
                token,
                &icons,
                &i18n,
            );
        });
        Ok(cq)
    })
}

fn reload_network_tab_task(
    content_entity: Entity,
    host_generation: u64,
    token: Uuid,
    preserve_ready: bool,
    icons_arc: SvgIconsArc,
    confirmed_clients: Option<crate::ui::ui_event::ClientSnapshot>,
    read: DisplayRead,
    pending_read: Option<PendingRead>,
) -> AsyncTask {
    AsyncTask::spawn(async move |ivk| {
        let (clients, candidates, access, pending) = tokio::join!(
            async {
                if let Some(clients) = confirmed_clients {
                    Ok(clients)
                } else {
                    ivk.get_discovered_clients().await.map(Into::into)
                }
            },
            ivk.get_discovery_candidates(),
            ivk.get_commercial_authorization(),
            ivk.get_pending_requests(),
        );
        let clients = clients
            .inspect_err(|error| warn!(%error, "Network client list unavailable"))
            .ok();
        let candidates = candidates.unwrap_or_default();
        let access = access
            .map(|view| view.access)
            .unwrap_or(lianyin_share::structs::commercial_authorization::CommercialAccessView::LocalOnly);
        let pending = pending.map(|result| result.requests);

        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            let follow_up = {
                let Some(mut refresh) = world.get_mut::<NetworkTabRefreshState>(content_entity) else {
                    return;
                };
                if refresh.in_flight != Some(token) {
                    return;
                }
                refresh.in_flight = None;
                std::mem::take(&mut refresh.dirty)
            };
            if !network_read_owner_is_current(world, content_entity, host_generation) {
                return;
            }
            if follow_up {
                world.commands().trigger(ReloadNetworkTab { preserve_ready: true });
                return;
            }
            if !read.is_current() {
                return;
            }
            let current_tab = world.get_resource::<SettingsTab>().copied().unwrap_or_default();
            let mut refresh_query = world.query::<(&NetworkTabRefreshState, &NetworkTabContentState)>();
            let Ok((refresh_state, content_state)) = refresh_query.get(world, content_entity) else {
                return;
            };

            let decision = decide_network_tab_load_application(
                current_tab,
                *content_state,
                refresh_state.token,
                token,
                preserve_ready,
                clients.is_some(),
            );
            let content_state = match decision {
                NetworkTabLoadDecision::IgnoreStale | NetworkTabLoadDecision::PreserveReady => return,
                NetworkTabLoadDecision::RenderReady => NetworkTabContentState::Ready,
                NetworkTabLoadDecision::RenderError => NetworkTabContentState::Error,
            };
            let pending = pending_read.filter(|read| read.is_current(world)).map(|_| pending);
            let i18n = world.resource::<crate::i18n::I18n>().clone();
            let running = network::network_running_from_world(world);
            if network::patch_network_clients(
                world,
                content_entity,
                clients.as_deref().unwrap_or_default(),
                &candidates,
                access,
                pending,
                content_state,
                running,
                &icons_arc,
                &i18n,
            ) && let Some(mut state) = world.get_mut::<NetworkTabContentState>(content_entity)
            {
                state.set_if_neq(content_state);
            }
        });
        Ok(cq)
    })
}

// ─── 分类导航与内容加载 ──────────────────────────────────────────────────────

fn on_open_settings_category(ev: On<OpenSettingsCategory>, mut navigation: PageNavigator) {
    let route = match ev.0 {
        SettingsTab::Account => R_SETTINGS_ACCOUNT,
        SettingsTab::General => R_SETTINGS_GENERAL,
        SettingsTab::Network => R_SETTINGS_NETWORK,
        SettingsTab::Audio => R_CONNECTION_OUTPUTS,
        SettingsTab::Theme => R_SETTINGS_THEME,
        SettingsTab::Data => R_SETTINGS_DATA,
        SettingsTab::About => R_SETTINGS_ABOUT,
    };
    if navigation.has_pending() {
        return;
    }
    if navigation.current().is_some_and(|page| page.route_id == route) {
        if navigation
            .current()
            .is_some_and(|page| page.params.raw("view") == Some("cache"))
        {
            navigation.back_or_parent();
        }

        return;
    }
    if let Err(error) = navigation.push(page_location(route, PageArgs::new())) {
        warn!(?error, "settings category navigation rejected");
    }
}

fn on_settings_back_to_categories(_ev: On<SettingsBackToCategories>, mut navigation: PageNavigator) {
    navigation.back_or_parent();
}

// ═══════════════════════════════════════════════════════════════════════════
// 共享 UI 构建辅助
// ═══════════════════════════════════════════════════════════════════════════

pub(crate) fn preference_card() -> impl Bundle {
    (
        Node {
            flex_direction: FlexDirection::Column,
            width: Val::Percent(100.0),
            min_width: Val::ZERO,
            flex_shrink: 0.0,
            border_radius: BorderRadius::all(Val::Px(14.0)),
            ..default()
        },
        ThemeBackgroundColor(tokens::BG_CARD),
    )
}

pub(crate) fn preference_section<B: Bundle>(title: String, rows: B) -> impl Bundle {
    preference_section_content(title, preference_group(rows))
}

fn preference_section_content(title: String, content: impl Bundle) -> impl Bundle {
    (
        Node {
            flex_direction: FlexDirection::Column,
            row_gap: Val::Px(10.0),
            flex_shrink: 0.0,
            ..default()
        },
        children![preference_heading(title), content],
    )
}

fn preference_heading(title: String) -> impl Bundle {
    (
        Text::new(title),
        ui_widget::ui_text_font(16.0).with_font_weight(bevy::text::FontWeight::SEMIBOLD),
        bevy::text::LineHeight::Px(22.0),
        ThemeTextColor(tokens::TEXT_PRIMARY),
    )
}

fn preference_group(rows: impl Bundle) -> impl Bundle {
    (preference_card(), ClassList::new("ly-preference-group"), rows)
}

// ─── ZoneListChanged 事件 ───────────────────────────────────────────────────

fn on_zone_list_changed_settings(
    ev: On<ZoneListChanged>,
    mut commands: Commands,
    mut tab_content: Query<(Entity, &mut AudioTabRefreshState), With<SettingsTabContent>>,
    tab_res: Option<Res<SettingsTab>>,
    source: Option<Res<DisplayInvalidation>>,
) {
    let read = source
        .as_deref()
        .map(DisplayInvalidation::device_read)
        .unwrap_or_default();
    let Some(tab) = tab_res else { return };
    if *tab != SettingsTab::Audio {
        return;
    }
    let Ok((content_entity, mut refresh_state)) = tab_content.single_mut() else {
        return;
    };
    let ticket = match refresh_state.phase {
        AudioProjectionPhase::Loading { .. } => {
            refresh_state.mark_loading_dirty();
            return;
        }
        AudioProjectionPhase::LoadFailed => {
            let retry = refresh_state.retry_failed_bootstrap();
            drop(refresh_state);
            if let Some(ticket) = retry {
                commands.trigger(ReloadAudioProjection { content_entity, ticket });
            }
            return;
        }
        AudioProjectionPhase::Ready => {
            let Some(ticket) = refresh_state.reserve_zone_list() else {
                return;
            };
            ticket
        }
        AudioProjectionPhase::Inactive => return,
    };

    let zones = ev.zones.clone();
    commands.queue(move |world: &mut World| {
        if read.is_current()
            && matches!(world.get_resource::<SettingsTab>(), Some(SettingsTab::Audio))
            && world
                .get::<AudioTabRefreshState>(content_entity)
                .is_some_and(|state| state.accepts_zone(ticket))
        {
            refresh_output_zone_relations(world, &zones);
        }
    });
}

/// Audio list reads remain owned by this mounted tab.
#[derive(Event)]
struct RefreshAudioDeviceProjection;

fn on_devices_changed_settings(
    _ev: On<DevicesChanged>,
    commands: Commands,
    tab_content: Query<(Entity, &mut AudioTabRefreshState), With<SettingsTabContent>>,
    tab_res: Option<Res<SettingsTab>>,
    source: Option<Res<DisplayInvalidation>>,
) {
    refresh_audio_device_projection(
        commands,
        tab_content,
        tab_res,
        source
            .as_deref()
            .map(DisplayInvalidation::device_read)
            .unwrap_or_default(),
    );
}

fn on_refresh_audio_device_projection(
    _ev: On<RefreshAudioDeviceProjection>,
    commands: Commands,
    tab_content: Query<(Entity, &mut AudioTabRefreshState), With<SettingsTabContent>>,
    tab_res: Option<Res<SettingsTab>>,
    source: Option<Res<DisplayInvalidation>>,
) {
    refresh_audio_device_projection(
        commands,
        tab_content,
        tab_res,
        source
            .as_deref()
            .map(DisplayInvalidation::device_read)
            .unwrap_or_default(),
    );
}

fn refresh_audio_device_projection(
    mut commands: Commands,
    mut tab_content: Query<(Entity, &mut AudioTabRefreshState), With<SettingsTabContent>>,
    tab_res: Option<Res<SettingsTab>>,
    read: DisplayRead,
) {
    if !matches!(tab_res.as_deref(), Some(SettingsTab::Audio)) {
        return;
    }
    let Ok((content_entity, mut state)) = tab_content.single_mut() else {
        return;
    };
    let ticket = match state.phase {
        AudioProjectionPhase::Loading { .. } => {
            state.mark_loading_dirty();
            return;
        }
        AudioProjectionPhase::LoadFailed => {
            if let Some(ticket) = state.retry_failed_bootstrap() {
                commands.trigger(ReloadAudioProjection { content_entity, ticket });
            }
            return;
        }
        AudioProjectionPhase::Ready => {
            if state.device_refresh.is_some() {
                state.reserve(true, true);
                state.device_refresh_dirty = true;
                return;
            }
            let Some(ticket) = state.reserve_devices_and_zones() else {
                return;
            };
            state.device_refresh = Some(ticket);
            ticket
        }
        AudioProjectionPhase::Inactive => return,
    };
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let result = fetch_audio_tab_payload(&ivk).await;
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            if !matches!(world.get_resource::<SettingsTab>(), Some(SettingsTab::Audio)) {
                return;
            }
            let Some(mut state) = world.get_mut::<AudioTabRefreshState>(content_entity) else {
                return;
            };
            if state.device_refresh != Some(ticket) {
                return;
            }
            state.device_refresh = None;
            let follow_up = std::mem::take(&mut state.device_refresh_dirty);
            let devices_current = read.is_current() && state.accepts_device(ticket);
            let zones_current = read.is_current() && state.accepts_zone(ticket);
            drop(state);
            match result {
                Ok((viewer, zones, devices)) => {
                    if devices_current {
                        replace_audio_device_list_projection(viewer, world, devices);
                    }
                    if zones_current {
                        refresh_output_zone_relations(world, &zones);
                    }
                }
                Err(error) => warn!(%error, "Audio projection refresh failed; retaining content"),
            }
            if follow_up {
                world.commands().trigger(RefreshAudioDeviceProjection);
            }
        });
        Ok(cq)
    }));
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use crate::ui::viewport::ViewportSize;
    use anyhow::anyhow;
    use bevy::prelude::{App, Entity, On, ResMut, Resource};
    use lianyin_share::EndpointId;
    use lianyin_share::structs::{
        invoke::Ivk,
        player_state::{
            AudioDeviceInfoSerializable, DeviceOccupancy, DeviceStatus, PlaybackState, VolumeMode, ZoneInfo,
        },
    };
    use tokio::{sync::mpsc::channel, time::timeout};

    use super::{
        AudioProjectionPhase, AudioTabRefreshState, DeviceRestoreChangeScope, NetworkTabContentState,
        NetworkTabLoadDecision, ReloadAudioProjection, SettingsMobilePane, SettingsTab, SettingsTabContent,
        decide_network_tab_load_application, desktop_only_setting_visible, fetch_audio_tab_payload,
        on_devices_changed_settings, on_reload_audio_projection, remote_relation_restore_absent,
        remove_terminal_remote_relation_from_zones, settings_navigation_projection,
    };
    use crate::emit_handler::DeviceRestoreRefreshState;
    use crate::invoke_sender::InvokeSender;
    use crate::plugin::AsyncTask;
    use crate::ui::ui_event::DevicesChanged;

    #[test]
    fn settings_navigation_projects_mobile_index_and_detail_visibility() {
        let index = settings_navigation_projection(ViewportSize::Compact, SettingsMobilePane::Categories);
        assert!(index.categories_visible);
        assert!(!index.detail_visible);
        assert!(!index.detail_header_visible);

        let detail = settings_navigation_projection(ViewportSize::Small, SettingsMobilePane::Detail);
        assert!(!detail.categories_visible);
        assert!(detail.detail_visible);
        assert!(detail.detail_header_visible);
    }

    #[test]
    fn settings_tab_inventory_contains_only_supported_tabs() {
        assert_eq!(
            SettingsTab::all(),
            &[
                SettingsTab::Account,
                SettingsTab::General,
                SettingsTab::Theme,
                SettingsTab::Data,
                SettingsTab::About,
            ],
        );
    }

    #[test]
    fn desktop_only_setting_visibility_matches_android_context() {
        assert!(desktop_only_setting_visible(false));
        assert!(!desktop_only_setting_visible(true));
    }

    #[test]
    fn settings_navigation_projects_desktop_visibility_and_category_width() {
        let narrow = settings_navigation_projection(ViewportSize::Medium, SettingsMobilePane::Categories);
        assert!(narrow.categories_visible);
        assert!(narrow.detail_visible);
        assert!(narrow.detail_header_visible);
        assert_eq!(narrow.category_width, 192.0);

        let wide = settings_navigation_projection(ViewportSize::Large, SettingsMobilePane::Detail);
        assert!(wide.categories_visible);
        assert!(wide.detail_visible);
        assert_eq!(wide.category_width, 240.0);
    }

    #[test]
    fn settings_title_and_body_share_the_centered_workspace_width() {
        use super::apply_settings_detail_insets;
        use bevy::prelude::{Node, UiRect, px};

        let mut title = Node::default();
        let mut body = Node::default();
        apply_settings_detail_insets(&mut title, 2400.0, ViewportSize::UltraWide, 12.0);
        apply_settings_detail_insets(&mut body, 2400.0, ViewportSize::UltraWide, 16.0);
        // The 1088-wide workspace starts at 656, then has 24 of outer
        // padding and a 240-wide sidebar separated by a 28-wide gap.
        assert_eq!(body.padding, UiRect::new(px(948), px(680), px(0), px(0)));
        assert_eq!(title.padding, body.padding);

        apply_settings_detail_insets(&mut body, 390.0, ViewportSize::Compact, 16.0);
        assert_eq!(body.padding, UiRect::horizontal(px(16)));
    }

    fn test_zone(id: &str, name: &str, devices: Vec<&str>) -> ZoneInfo {
        ZoneInfo {
            id: id.to_string(),
            name: name.to_string(),
            playback_state: PlaybackState::Stopped,
            current_track: None,
            volume: 1.0,
            devices: devices.into_iter().map(str::to_string).collect(),
            output_device_names: Default::default(),
            sort_order: 0,
        }
    }

    fn ready_audio_projection_state() -> AudioTabRefreshState {
        let mut state = AudioTabRefreshState::default();
        let ticket = state.begin_bootstrap();
        assert!(state.finish_bootstrap(ticket).is_ready());
        state
    }

    #[test]
    fn audio_projection_d_then_z_keeps_device_and_latest_zone() {
        let mut state = ready_audio_projection_state();
        let devices = state.reserve_devices_and_zones().expect("ready device refresh");
        let zones = state.reserve_zone_list().expect("ready zone refresh");

        assert!(state.accepts_device(devices));
        assert!(!state.accepts_zone(devices));
        assert!(state.accepts_zone(zones));
    }

    #[test]
    fn audio_projection_z_then_d_accepts_latest_device_and_zone() {
        let mut state = ready_audio_projection_state();
        let zones = state.reserve_zone_list().expect("ready zone refresh");
        let devices = state.reserve_devices_and_zones().expect("ready device refresh");

        assert!(!state.accepts_zone(zones));
        assert!(state.accepts_device(devices));
        assert!(state.accepts_zone(devices));
    }

    #[test]
    fn audio_projection_new_bootstrap_rejects_old_tickets() {
        let mut state = ready_audio_projection_state();
        let old = state.reserve_devices_and_zones().expect("ready refresh");

        state.begin_bootstrap();

        assert_eq!(state.phase, AudioProjectionPhase::Loading { dirty: false });
        assert!(!state.accepts_device(old));
        assert!(!state.accepts_zone(old));
    }

    #[test]
    fn audio_projection_generation_overflow_rotates_token_without_wrap() {
        let mut state = ready_audio_projection_state();
        state.device_list_generation = u64::MAX;
        let old_token = state.refresh_token;

        let ticket = state.reserve_devices_and_zones().expect("overflow refresh");

        assert_ne!(state.refresh_token, old_token);
        assert_eq!(state.device_list_generation, 1);
        assert_eq!(state.zone_list_generation, 1);
        assert!(state.accepts_device(ticket));
        assert!(state.accepts_zone(ticket));
    }

    #[test]
    fn audio_projection_loading_event_retries_bootstrap_before_ready() {
        let mut state = AudioTabRefreshState::default();
        let first = state.begin_bootstrap();
        assert!(state.mark_loading_dirty());

        let decision = state.finish_bootstrap(first);
        let second = decision.reload_ticket().expect("dirty bootstrap must reload");

        assert_eq!(state.phase, AudioProjectionPhase::Loading { dirty: false });
        assert!(!state.accepts_device(first));
        assert!(state.accepts_device(second));
        assert!(state.finish_bootstrap(second).is_ready());
    }

    #[test]
    fn audio_projection_loading_repeated_events_coalesce() {
        let mut state = AudioTabRefreshState::default();
        let first = state.begin_bootstrap();

        assert!(state.mark_loading_dirty());
        assert!(!state.mark_loading_dirty());

        let decision = state.finish_bootstrap(first);
        assert!(decision.reload_ticket().is_some());
    }

    #[test]
    fn audio_projection_failed_bootstrap_retries_on_next_event() {
        let mut state = AudioTabRefreshState::default();
        let first = state.begin_bootstrap();

        assert!(state.fail_bootstrap(first));
        assert_eq!(state.phase, AudioProjectionPhase::LoadFailed);
        let retry = state.retry_failed_bootstrap().expect("event-driven retry");
        assert_eq!(state.phase, AudioProjectionPhase::Loading { dirty: false });
        assert!(state.accepts_device(retry));
        assert!(state.accepts_zone(retry));
        assert!(state.retry_failed_bootstrap().is_none());
    }

    #[test]
    fn audio_projection_restore_observation_rejects_device_after_newer_devices_changed() {
        let mut state = ready_audio_projection_state();
        let observation = state.observe_ready().expect("ready observation");
        let newer = state.reserve_devices_and_zones().expect("newer device refresh");

        let restore = state.reserve_unchanged_from(observation, true, true);

        assert!(restore.is_none());
        assert!(state.accepts_device(newer));
        assert!(state.accepts_zone(newer));
    }

    #[test]
    fn audio_projection_remote_restore_observation_rejects_zone_after_newer_zone_changed() {
        let mut state = ready_audio_projection_state();
        let observation = state.observe_ready().expect("ready observation");
        let newer_zone = state.reserve_zone_list().expect("newer zone refresh");

        let restore = state
            .reserve_unchanged_from(observation, true, true)
            .expect("unchanged device remains committable");

        assert!(restore.device_list_generation.is_some());
        assert!(restore.zone_list_generation.is_none());
        assert!(state.accepts_device(restore));
        assert!(state.accepts_zone(newer_zone));
    }

    #[test]
    fn audio_projection_restore_observation_commits_unchanged_parts_only() {
        let mut state = ready_audio_projection_state();
        let observation = state.observe_ready().expect("ready observation");
        state.reserve_zone_list().expect("newer zone refresh");
        let device_before = state.device_list_generation;
        let zone_before = state.zone_list_generation;

        let restore = state
            .reserve_unchanged_from(observation, true, true)
            .expect("device-only restore ticket");

        assert_eq!(state.device_list_generation, device_before + 1);
        assert_eq!(state.zone_list_generation, zone_before);
        assert!(restore.device_list_generation.is_some());
        assert!(restore.zone_list_generation.is_none());
    }

    #[test]
    fn audio_projection_stale_restore_does_not_advance_list_generations() {
        let mut state = ready_audio_projection_state();
        let stale_observation = state.observe_ready().expect("ready observation");
        state.reserve_devices_and_zones().expect("newer projection");
        let generations = (state.device_list_generation, state.zone_list_generation);

        assert!(state.reserve_unchanged_from(stale_observation, true, true).is_none());
        assert_eq!((state.device_list_generation, state.zone_list_generation), generations);
    }

    #[test]
    fn audio_projection_restore_observation_supersedes_older_reserved_device_refresh() {
        let mut state = ready_audio_projection_state();
        let older = state
            .reserve_devices_and_zones()
            .expect("older in-flight device refresh");
        let observation = state.observe_ready().expect("observation after reservation");

        let restore = state
            .reserve_unchanged_from(observation, true, false)
            .expect("newer complete device snapshot");

        assert!(!state.accepts_device(older));
        assert!(state.accepts_device(restore));
    }

    #[derive(Resource, Default)]
    struct AudioAsyncTaskCount(u32);

    fn projection_observer_test_app(state: AudioTabRefreshState) -> (App, Entity) {
        let mut app = App::new();
        app.insert_resource(SettingsTab::Audio);
        app.init_resource::<AudioAsyncTaskCount>();
        app.add_observer(on_devices_changed_settings)
            .add_observer(on_reload_audio_projection)
            .add_observer(|_event: On<AsyncTask>, mut count: ResMut<AudioAsyncTaskCount>| {
                count.0 += 1;
            });
        let content = app.world_mut().spawn((SettingsTabContent, state)).id();
        (app, content)
    }

    // T2 regression: the real mounted owner must settle an error and consume
    // one retained invalidation. No window/assets are needed when reads fail.
    #[tokio::test]
    async fn network_notification_batch_ready_audio_failure_settles_one_follow_up_without_spinning() {
        #[derive(Resource, Default)]
        struct Tasks(Vec<AsyncTask>);
        let mut app = App::new();
        app.insert_resource(SettingsTab::Audio)
            .init_resource::<Tasks>()
            .add_observer(on_devices_changed_settings)
            .add_observer(super::on_refresh_audio_device_projection)
            .add_observer(|mut event: On<AsyncTask>, mut tasks: ResMut<Tasks>| {
                tasks.0.push(AsyncTask(event.0.take()));
            });
        let content = app
            .world_mut()
            .spawn((SettingsTabContent, ready_audio_projection_state()))
            .id();
        let retained = app.world_mut().spawn(bevy::prelude::ChildOf(content)).id();
        app.world_mut().trigger(DevicesChanged);
        app.world_mut().flush();
        let mut first = app.world_mut().resource_mut::<Tasks>().0.pop().unwrap();
        let (ivk_tx, mut rx) = channel(1);
        let first = tokio::spawn(first.0.take().unwrap()(InvokeSender { ivk_tx }));
        let Ivk::GetAllZones(reply) = rx.recv().await.unwrap() else {
            panic!("audio payload query");
        };
        for _ in 0..100 {
            app.world_mut().trigger(DevicesChanged);
        }
        app.world_mut().flush();
        assert!(
            app.world().resource::<Tasks>().0.is_empty(),
            "only the original audio read may be in flight"
        );
        reply.send(Err(anyhow!("first read failed"))).unwrap();
        first.await.unwrap().unwrap().apply(app.world_mut());
        app.world_mut().flush();
        assert_eq!(
            app.world().resource::<Tasks>().0.len(),
            1,
            "failure must release the owner and keep one follow-up"
        );
        let mut follow_up = app.world_mut().resource_mut::<Tasks>().0.pop().unwrap();
        let (ivk_tx, mut rx) = channel(1);
        let follow_up = tokio::spawn(follow_up.0.take().unwrap()(InvokeSender { ivk_tx }));
        let Ivk::GetAllZones(reply) = rx.recv().await.unwrap() else {
            panic!("current follow-up query");
        };
        reply.send(Err(anyhow!("latest read failed"))).unwrap();
        follow_up.await.unwrap().unwrap().apply(app.world_mut());
        app.update();
        app.update();
        assert!(
            app.world().resource::<Tasks>().0.is_empty(),
            "a consumed hint must not retry itself after failure"
        );
        assert!(
            app.world().get_entity(retained).is_ok(),
            "transient read failures retain mounted content"
        );
        app.world_mut().trigger(DevicesChanged);
        app.world_mut().flush();
        assert_eq!(
            app.world().resource::<Tasks>().0.len(),
            1,
            "a later real invalidation can retry the released owner"
        );
    }

    #[test]
    fn output_route_ux_device_change_during_audio_loading_requires_fresh_projection() {
        use bevy::prelude::*;
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, bevy::asset::AssetPlugin::default()));
        app.init_resource::<Assets<Image>>();
        app.init_asset::<bevy_resvg::vector::asset::SvgAsset>();
        app.insert_resource(crate::i18n::build_i18n("en"));
        let asset_server = app.world().resource::<AssetServer>().clone();
        app.insert_resource(crate::plugin::svg_icon::ResSvgIcons {
            icons: crate::plugin::svg_icon::Icons::new(asset_server),
        });
        app.add_plugins(super::SettingsPlugin);
        app.insert_resource(SettingsTab::Audio);
        let mut state = AudioTabRefreshState::default();
        let first = state.begin_bootstrap();
        let content = app.world_mut().spawn((SettingsTabContent, state)).id();

        app.world_mut().trigger(DevicesChanged);
        app.world_mut().flush();
        let reload = app
            .world_mut()
            .get_mut::<AudioTabRefreshState>(content)
            .expect("audio page")
            .finish_bootstrap(first)
            .reload_ticket();
        assert!(
            reload.is_some(),
            "device change must invalidate the in-flight candidate projection"
        );
    }

    #[test]
    fn audio_projection_loading_event_before_bootstrap_completion_reloads_current_payload() {
        let mut state = AudioTabRefreshState::default();
        let first = state.begin_bootstrap();
        let (mut app, content) = projection_observer_test_app(state);

        app.world_mut().trigger(DevicesChanged);
        assert_eq!(app.world().resource::<AudioAsyncTaskCount>().0, 0);
        let next = app
            .world_mut()
            .get_mut::<AudioTabRefreshState>(content)
            .expect("audio state")
            .finish_bootstrap(first)
            .reload_ticket()
            .expect("dirty bootstrap reload");
        app.world_mut().trigger(ReloadAudioProjection {
            content_entity: content,
            ticket: next,
        });
        app.world_mut().flush();

        assert_eq!(app.world().resource::<AudioAsyncTaskCount>().0, 1);
    }

    #[tokio::test]
    async fn audio_projection_cold_failure_offers_one_retry_on_the_mounted_page() {
        use bevy::prelude::*;
        #[derive(Resource, Default)]
        struct Tasks(Vec<AsyncTask>);
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default(), bevy::scene::ScenePlugin));
        let i18n = crate::i18n::build_i18n("en");
        let mut state = AudioTabRefreshState::default();
        let ticket = state.begin_bootstrap();
        app.insert_resource(SettingsTab::Audio)
            .insert_resource(i18n.clone())
            .init_resource::<Tasks>()
            .add_observer(on_reload_audio_projection)
            .add_observer(|mut ev: On<AsyncTask>, mut tasks: ResMut<Tasks>| tasks.0.push(AsyncTask(ev.0.take())));
        let world = app.world_mut();
        let content_entity = world
            .spawn((
                SettingsTabContent,
                state,
                children![super::settings_tab_loading_content(i18n.clone())],
            ))
            .id();
        world.trigger(super::ReloadAudioProjection { content_entity, ticket });
        world.flush();
        let mut task = world.resource_mut::<Tasks>().0.pop().unwrap();
        let (ivk_tx, mut rx) = channel(1);
        let run = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx }));
        let Ivk::GetAllZones(reply) = rx.recv().await.unwrap() else {
            panic!("audio bootstrap")
        };
        reply.send(Err(anyhow::anyhow!("synthetic roster failure"))).unwrap();
        run.await.unwrap().unwrap().apply(world);
        world.flush();
        assert!(
            world
                .query::<&Text>()
                .iter(world)
                .any(|text| text.0 == i18n.t("settings-audio-load-failed"))
        );
        let button = world
            .query_filtered::<Entity, With<bevy::ui_widgets::Button>>()
            .single(world)
            .unwrap();
        world.trigger(ui_widget::TapActivate { entity: button });
        world.trigger(ui_widget::TapActivate { entity: button });
        world.flush();
        assert_eq!(world.resource::<Tasks>().0.len(), 1);
    }

    #[test]
    fn audio_projection_failed_bootstrap_preserves_children_and_recovers_on_event() {
        let mut state = AudioTabRefreshState::default();
        let failed = state.begin_bootstrap();
        assert!(state.fail_bootstrap(failed));
        let (mut app, content) = projection_observer_test_app(state);
        let old_child = app.world_mut().spawn_empty().id();
        app.world_mut().entity_mut(content).add_child(old_child);

        app.world_mut().trigger(DevicesChanged);
        app.world_mut().flush();

        assert!(app.world().get_entity(old_child).is_ok());
        assert_eq!(app.world().resource::<AudioAsyncTaskCount>().0, 1);
        assert!(matches!(
            app.world()
                .get::<AudioTabRefreshState>(content)
                .expect("audio state")
                .phase,
            AudioProjectionPhase::Loading { dirty: false }
        ));
    }

    #[test]
    fn remote_restore_projection_keeps_authority_gate_before_local_commit() {
        let scope = DeviceRestoreChangeScope::RemoteRelation {
            owner_endpoint_id: "f2d1b507a87f1c15b561652df30d35ef6624dcfd0854bab9f2c2977aadf108d0"
                .parse::<EndpointId>()
                .expect("endpoint"),
            stable_device_id: "speaker-a".to_string(),
        };
        let mut authority = DeviceRestoreRefreshState::default();
        let stale = authority.reserve(&scope).expect("stale authority generation");
        authority.reserve(&scope).expect("current authority generation");
        let mut projection = ready_audio_projection_state();
        let observation = projection.observe_ready().expect("ready observation");
        let before = (projection.device_list_generation, projection.zone_list_generation);

        if authority.should_apply_final_snapshot(&scope, stale, Some(1)) {
            projection.reserve_unchanged_from(observation, true, true);
        }

        assert_eq!(
            (projection.device_list_generation, projection.zone_list_generation,),
            before
        );
    }

    fn test_remote_device(id: &str) -> AudioDeviceInfoSerializable {
        AudioDeviceInfoSerializable {
            candidate_online: None,
            output_route_policy: None,
            id: id.to_string(),
            name: "Remote Speaker".to_string(),
            nickname: None,
            device_type: "Speaker".to_string(),
            sample_rate: None,
            channels: None,
            is_default: false,
            enabled: true,
            status: DeviceStatus::Connected,
            occupancy: DeviceOccupancy::Free,
            direct_capable: false,
            delay_ms: 0.0,
            volume_mode: VolumeMode::Level,
            current_zone_id: String::new(),
            supported_qualities: Vec::new(),
            selected_quality: None,
            direct: false,
            device_instance_id: None,
            endpoint_id: Some(
                "f2d1b507a87f1c15b561652df30d35ef6624dcfd0854bab9f2c2977aadf108d0"
                    .parse::<EndpointId>()
                    .expect("valid test endpoint id"),
            ),
            client_name: Some("Remote Client".to_string()),
            owner_epoch: None,
            remote_owner: None,
            claim_allowed: true,
            share_intent: Default::default(),
            allow_auto_restore: false,
            auto_restore_disable_pending: false,
            share_revision: 0,
            revocation_state: Default::default(),
            restore_state: None,
        }
    }

    #[test]
    fn terminal_delete_pending_is_absent_before_database_delete_finishes() {
        let snapshot = lianyin_share::structs::invoke::GetRemoteRelationRestoreAuthorityReturn {
            relation: None,
            terminal_delete_pending: true,
        };

        assert!(remote_relation_restore_absent(&snapshot));
    }

    #[test]
    fn successful_terminal_delete_converges_to_absent_authority() {
        let snapshot = lianyin_share::structs::invoke::GetRemoteRelationRestoreAuthorityReturn {
            relation: None,
            terminal_delete_pending: false,
        };

        assert!(remote_relation_restore_absent(&snapshot));
    }

    #[test]
    fn nonterminal_durable_relation_is_not_removed_or_toasted() {
        let snapshot = lianyin_share::structs::invoke::GetRemoteRelationRestoreAuthorityReturn {
            relation: Some(lianyin_share::structs::invoke::RemoteRelationRestoreAuthority { share_revision: 7 }),
            terminal_delete_pending: false,
        };

        assert!(!remote_relation_restore_absent(&snapshot));
    }

    #[test]
    fn terminal_relation_removes_only_matching_global_zone_member() {
        let owner: lianyin_share::EndpointId = "f2d1b507a87f1c15b561652df30d35ef6624dcfd0854bab9f2c2977aadf108d0"
            .parse()
            .expect("owner endpoint");
        let matching = format!("remote:{owner}:speaker-a");
        let other_raw = format!("remote:{owner}:speaker-b");
        let other_owner = "remote:other-owner:speaker-a".to_string();
        let scope = DeviceRestoreChangeScope::RemoteRelation {
            owner_endpoint_id: owner,
            stable_device_id: matching.clone(),
        };
        let mut zones = vec![test_zone(
            "zone-a",
            "Zone A",
            vec![
                matching.as_str(),
                other_raw.as_str(),
                other_owner.as_str(),
                "local-speaker",
            ],
        )];
        let devices = vec![matching.clone(), other_raw.clone(), "local-speaker".to_string()];
        let devices_before = devices.clone();

        let DeviceRestoreChangeScope::RemoteRelation { stable_device_id, .. } = &scope else {
            panic!("remote relation scope");
        };
        remove_terminal_remote_relation_from_zones(&mut zones, stable_device_id);

        assert_eq!(
            zones[0].devices,
            vec![other_raw, other_owner, "local-speaker".to_string()]
        );
        assert_eq!(devices, devices_before);
    }

    #[test]
    fn network_ready_error_with_preserve_ready_keeps_existing_ready_content() {
        let token = uuid::Uuid::now_v7();

        let decision = decide_network_tab_load_application(
            SettingsTab::Network,
            NetworkTabContentState::Ready,
            token,
            token,
            true,
            false,
        );

        assert_eq!(decision, NetworkTabLoadDecision::PreserveReady);
    }

    #[test]
    fn network_loading_error_renders_inline_error_state() {
        let token = uuid::Uuid::now_v7();

        let decision = decide_network_tab_load_application(
            SettingsTab::Network,
            NetworkTabContentState::Loading,
            token,
            token,
            true,
            false,
        );

        assert_eq!(decision, NetworkTabLoadDecision::RenderError);
    }

    #[test]
    fn non_network_result_is_ignored_by_current_tab_check() {
        let token = uuid::Uuid::now_v7();

        let decision = decide_network_tab_load_application(
            SettingsTab::Audio,
            NetworkTabContentState::Loading,
            token,
            token,
            false,
            false,
        );

        assert_eq!(decision, NetworkTabLoadDecision::IgnoreStale);
    }

    #[test]
    fn network_ok_renders_ready_state() {
        let token = uuid::Uuid::now_v7();

        let decision = decide_network_tab_load_application(
            SettingsTab::Network,
            NetworkTabContentState::Loading,
            token,
            token,
            false,
            true,
        );

        assert_eq!(decision, NetworkTabLoadDecision::RenderReady);
    }

    #[test]
    fn network_stale_token_does_not_apply_result() {
        let decision = decide_network_tab_load_application(
            SettingsTab::Network,
            NetworkTabContentState::Loading,
            uuid::Uuid::now_v7(),
            uuid::Uuid::now_v7(),
            false,
            true,
        );

        assert_eq!(decision, NetworkTabLoadDecision::IgnoreStale);
    }

    #[test]
    fn network_existing_error_does_not_preserve_ready_content() {
        let token = uuid::Uuid::now_v7();

        let decision = decide_network_tab_load_application(
            SettingsTab::Network,
            NetworkTabContentState::Error,
            token,
            token,
            true,
            false,
        );

        assert_eq!(decision, NetworkTabLoadDecision::RenderError);
    }

    #[tokio::test]
    async fn data_initial_read_finishes_on_its_retained_owner_while_another_category_is_active() {
        // T2: actual Data initialization/Invoke/CQ, the hidden owner remains a valid consumer.
        use super::*;
        use crate::plugin::svg_icon::Icons;
        use bevy::asset::{AssetApp, AssetPlugin};
        #[derive(Resource, Default)]
        struct Loads(Vec<AsyncTask>);
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default()))
            .init_asset::<bevy_resvg::prelude::SvgAsset>()
            .insert_resource(crate::i18n::build_i18n("en"))
            .insert_resource(SettingsTab::Data)
            .init_resource::<Loads>()
            .add_observer(|mut event: On<AsyncTask>, mut tasks: ResMut<Loads>| tasks.0.push(AsyncTask(event.0.take())));
        let icons = Icons::new(app.world().resource::<AssetServer>().clone());
        app.insert_resource(ResSvgIcons { icons });
        let owner = app
            .world_mut()
            .spawn((SettingsCategoryContent(SettingsTab::Data), SettingsTabContent))
            .id();
        initialize_category_content(app.world_mut(), owner, SettingsTab::Data);
        app.update();
        let mut task = app.world_mut().resource_mut::<Loads>().0.pop().expect("Data load task");
        let run = task.0.take().unwrap();
        let (ivk_tx, mut ivk_rx) = channel(1);
        let invocation = tokio::spawn(run(InvokeSender { ivk_tx }));
        let Some(Ivk::GetDbStats(reply)) = ivk_rx.recv().await else {
            panic!("Data stats Invoke");
        };
        reply
            .send(Ok(lianyin_share::structs::invoke::DbStats {
                music_count: 27,
                library_count: 2,
                music_list_count: 3,
                device_config_count: 0,
                zone_config_count: 0,
                loudness_count: 0,
                cover_cache_size_bytes: 0,
                audio_cache: Default::default(),
                main_library_audio: Default::default(),
                cleanup_libraries: vec![],
                main_shared: false,
                audio_retention: Default::default(),
                skip_lossy_upscales: true,
            }))
            .unwrap();
        let mut result = invocation.await.unwrap().unwrap();
        app.world_mut().entity_mut(owner).remove::<SettingsTabContent>();
        app.world_mut().insert_resource(SettingsTab::General);
        result.apply(app.world_mut());
        assert_eq!(
            app.world_mut()
                .query_filtered::<Entity, With<data::DataTabRoot>>()
                .iter(app.world())
                .count(),
            1
        );
        assert!(
            app.world_mut()
                .query::<&Text>()
                .iter(app.world())
                .any(|text| text.0.contains("27"))
        );
    }

    #[test]
    fn settings_audio_payload_reads_runtime_output_memberships_without_sync_snapshots() {
        let runtime = tokio::runtime::Runtime::new().expect("tokio runtime");
        let (ivk_tx, mut ivk_rx) = channel(8);
        let invoke_sender = InvokeSender { ivk_tx };
        let remote_device_id = "remote:peer:speaker-a";
        let runtime_zones = vec![test_zone("zone-a", "Zone A", vec![remote_device_id])];
        let output_devices = vec![test_remote_device(remote_device_id)];

        runtime.block_on(async move {
            let handler = tokio::spawn(async move {
                let first = timeout(Duration::from_millis(100), ivk_rx.recv())
                    .await
                    .expect("expected get_all_zones invoke")
                    .expect("invoke channel closed unexpectedly");
                match first {
                    Ivk::GetAllZones(tx) => {
                        tx.send(Ok(runtime_zones.clone())).expect("send get_all_zones response");
                    }
                    other => panic!(
                        "expected get_all_zones invoke, got {:?}",
                        std::mem::discriminant(&other)
                    ),
                }

                let third = timeout(Duration::from_millis(100), ivk_rx.recv())
                    .await
                    .expect("expected get_output_devices invoke")
                    .expect("invoke channel closed unexpectedly");
                match third {
                    Ivk::GetOutputDevices(tx) => {
                        tx.send(Ok(output_devices.clone()))
                            .expect("send get_output_devices response");
                    }
                    other => panic!(
                        "expected get_output_devices invoke, got {:?}",
                        std::mem::discriminant(&other)
                    ),
                }
                match ivk_rx.recv().await.expect("local identity request") {
                    Ivk::GetLocalIdentity(reply) => {
                        reply
                            .send(Ok(lianyin_share::structs::identity::LocalIdentityInfo {
                                public_key: "f2d1b507a87f1c15b561652df30d35ef6624dcfd0854bab9f2c2977aadf108d0".into(),
                                display_name: "Local".into(),
                                device_type: lianyin_share::structs::identity::DeviceType::Desktop,
                            }))
                            .unwrap();
                    }
                    other => panic!("unexpected invoke: {:?}", std::mem::discriminant(&other)),
                }
            });

            let (_viewer, zones, devices) = fetch_audio_tab_payload(&invoke_sender)
                .await
                .expect("settings audio payload should load");

            assert_eq!(zones.len(), 1);
            assert_eq!(zones[0].id, "zone-a");
            assert_eq!(zones[0].name, "Zone A");
            assert_eq!(zones[0].devices, vec![remote_device_id.to_string()]);
            assert_eq!(devices.len(), 1);
            assert_eq!(devices[0].id, remote_device_id);

            handler.await.expect("invoke handler task should complete");
        });
    }

    #[test]
    fn settings_audio_payload_returns_error_when_output_devices_fail() {
        let runtime = tokio::runtime::Runtime::new().expect("tokio runtime");
        let (ivk_tx, mut ivk_rx) = channel(8);
        let invoke_sender = InvokeSender { ivk_tx };
        let zones = vec![test_zone("zone-a", "Zone A", vec!["dev-a"])];

        runtime.block_on(async move {
            let handler = tokio::spawn(async move {
                let first = timeout(Duration::from_millis(100), ivk_rx.recv())
                    .await
                    .expect("expected get_all_zones invoke")
                    .expect("invoke channel closed unexpectedly");
                match first {
                    Ivk::GetAllZones(tx) => {
                        tx.send(Ok(zones)).expect("send get_all_zones response");
                    }
                    other => panic!(
                        "expected get_all_zones invoke, got {:?}",
                        std::mem::discriminant(&other)
                    ),
                }

                let third = timeout(Duration::from_millis(100), ivk_rx.recv())
                    .await
                    .expect("expected get_output_devices invoke")
                    .expect("invoke channel closed unexpectedly");
                match third {
                    Ivk::GetOutputDevices(tx) => {
                        tx.send(Err(anyhow!("output devices unavailable")))
                            .expect("send get_output_devices error");
                    }
                    other => panic!(
                        "expected get_output_devices invoke, got {:?}",
                        std::mem::discriminant(&other)
                    ),
                }
            });

            let result = fetch_audio_tab_payload(&invoke_sender).await;
            assert!(result.is_err(), "output device failure must preserve the existing UI");

            handler.await.expect("invoke handler task should complete");
        });
    }
}
