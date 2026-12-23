pub(super) mod create_region;
mod device_card;
pub(super) mod file_behavior;
mod hw_occupancy;
pub(super) mod zone_actions;
pub(super) mod zone_add_device;
pub(super) mod zone_mixing;
pub(super) mod zone_preferences;

use crate::plugin::AsyncTask;
use bevy::{
    ecs::{relationship::RelatedSpawner, world::CommandQueue},
    prelude::*,
    ui::InteractionDisabled,
};
use fluent_bundle::FluentArgs;
use lianyin_share::structs::{
    invoke::InvokeSenderTrait,
    player_state::{AudioDeviceInfoSerializable, DeviceOccupancy, DeviceStatus, ZoneInfo},
};
use ui_widget::{ThemeBackgroundColor, ThemeTextColor, tokens};

use super::preference_section;
pub(crate) use device_card::{
    DeviceSettingsDialogOpenGate, cleanup_retired_device_projections, clear_device_settings_dialog_open_gate,
    expire_remote_claim_pending, on_devices_changed_device_settings_dialog, on_open_device_settings_dialog,
    on_open_force_release_dialog, on_open_remote_claim_pending_dialog, on_remote_claim_resolution, open_output_details,
    output_add_to_zone_button, refresh_matching_device_settings_dialog_only, replace_audio_device_list_projection,
};
pub(in crate::ui::view) use hw_occupancy::open_output_claims_button;
use hw_occupancy::{HwOccupySettingsMounted, auto_approve_hw_occupy_row, pending_claim_row};
pub(super) use hw_occupancy::{
    on_hw_occupy_settings_mounted, on_open_pending_hw_occupy_claims_dialog, on_pending_hw_occupy_claims_changed_audio,
};
pub(crate) use zone_actions::{OpenZoneOutputPicker, on_open_zone_rename_dialog};
pub(crate) use zone_mixing::panel as zone_mixing_panel;
pub(crate) use zone_preferences::{PreferenceField, sync_preference_view, zone_preference_pane};

pub(crate) fn remove_zone_output(button: Entity, zone_id: String, device_id: String, commands: &mut Commands) {
    commands.entity(button).insert(InteractionDisabled);
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let result = ivk
            .remove_device_from_zone(lianyin_share::structs::invoke::RemoveDeviceFromZoneInvoke { zone_id, device_id })
            .await;
        let mut queue = CommandQueue::default();
        queue.push(move |world: &mut World| {
            if let Ok(mut submit) = world.get_entity_mut(button) {
                submit.remove::<InteractionDisabled>();
                if result.is_err() {
                    world.trigger(crate::ui::ui_event::WarningEvent {
                        i18n_key: "settings-audio-zone-remove-failed".into(),
                        args: Default::default(),
                    });
                }
            }
        });
        Ok(queue)
    }));
}

fn card_parts(world: &World, root: Entity) -> Vec<Entity> {
    let mut result = Vec::new();
    let mut pending = vec![root];
    while let Some(entity) = pending.pop() {
        result.push(entity);
        if let Some(children) = world.get::<Children>(entity) {
            pending.extend(children.iter());
        }
    }
    result
}

// ─── Components ─────────────────────────────────────────────────────────────

pub(super) use device_card::AudioDeviceList;

// ─── Audio Tab ──────────────────────────────────────────────────────────────

pub(super) fn audio_tab_content(i18n: crate::i18n::I18n) -> impl Bundle {
    (
        Name::new("connection-outputs"),
        crate::ui::layout::ShellScrollEnd(20.0),
        ThemeBackgroundColor(tokens::WINDOW_BG),
        zone_add_device::OutputZoneRelations::default(),
        Node {
            flex_direction: FlexDirection::Column,
            width: percent(100),
            height: percent(100),
            overflow: Overflow::scroll_y(),
            ..default()
        },
        ui_widget::EnhancedScroll,
        ScrollPosition(Vec2::ZERO),
        children![(
            bevy_flair::prelude::ClassList::new("connection-audio-content"),
            Node {
                flex_direction: FlexDirection::Column,
                width: percent(100),
                align_self: AlignSelf::Center,
                row_gap: px(18),
                ..default()
            },
            children![audio_outputs(i18n)],
        )],
    )
}

fn audio_outputs(i18n: crate::i18n::I18n) -> impl Bundle {
    (
        Node {
            flex_direction: FlexDirection::Column,
            width: percent(100),
            min_width: px(0),
            row_gap: px(24),
            ..default()
        },
        Children::spawn(SpawnWith(move |outputs: &mut RelatedSpawner<ChildOf>| {
            outputs.spawn((
                AudioDeviceList,
                Node {
                    flex_direction: FlexDirection::Column,
                    width: Val::Percent(100.0),
                    min_width: Val::Px(0.0),
                    ..default()
                },
                children![super::settings_tab_loading_content(i18n.clone())],
            ));
            if crate::local_preview(outputs.world_mut()) {
                return;
            }
            outputs.spawn(preference_section(
                i18n.t("settings-audio-occupancy-section"),
                (
                    HwOccupySettingsMounted,
                    children![auto_approve_hw_occupy_row(i18n.clone()), pending_claim_row(i18n)],
                ),
            ));
        })),
    )
}

// These helpers update immutable theme components without emitting equal inserts.
fn patch_background(world: &mut World, entity: Entity, value: ThemeBackgroundColor) {
    if world
        .get::<ThemeBackgroundColor>(entity)
        .is_none_or(|old| old.0 != value.0)
        && let Ok(mut target) = world.get_entity_mut(entity)
    {
        target.insert(value);
    }
}
fn patch_text_color(world: &mut World, entity: Entity, value: ThemeTextColor) {
    if world.get::<ThemeTextColor>(entity).is_none_or(|old| old.0 != value.0)
        && let Ok(mut target) = world.get_entity_mut(entity)
    {
        target.insert(value);
    }
}

pub(super) fn refresh_output_zone_relations(world: &mut World, zones: &[ZoneInfo]) {
    zone_add_device::reconcile_requests(world, zones);
    zone_add_device::update_output_zone_relations(world, zones);
}

pub(super) fn audio_status_label(i18n: &crate::i18n::I18n, status: DeviceStatus) -> String {
    match status {
        DeviceStatus::Playing => i18n.t("settings-audio-status-playing"),
        DeviceStatus::Ready => i18n.t("settings-audio-status-ready"),
        DeviceStatus::Connected => i18n.t("settings-audio-status-connected"),
        DeviceStatus::Opening => i18n.t("settings-audio-status-opening"),
        DeviceStatus::Recovering => i18n.t("settings-audio-status-recovering"),
        DeviceStatus::Error => i18n.t("settings-audio-status-error"),
        DeviceStatus::Disconnected => i18n.t("settings-audio-status-disconnected"),
    }
}

pub(super) fn audio_source_label(i18n: &crate::i18n::I18n, client_name: Option<&str>) -> String {
    if let Some(client_name) = client_name {
        let mut args = FluentArgs::new();
        args.set("name", client_name.to_string());
        i18n.t_args("settings-audio-source-remote", &args)
    } else {
        i18n.t("settings-audio-source-local")
    }
}

fn audio_device_label_with_name(device: &AudioDeviceInfoSerializable, name: &str) -> String {
    if let Some(client_name) = device
        .client_name
        .as_deref()
        .map(str::trim)
        .filter(|client_name| !client_name.is_empty() && device.endpoint_id.is_some())
    {
        return format!("{}:{}", client_name, name);
    }

    name.to_string()
}

pub(super) fn audio_device_name(device: &AudioDeviceInfoSerializable) -> &str {
    device
        .nickname
        .as_deref()
        .map(str::trim)
        .filter(|nickname| !nickname.is_empty())
        .unwrap_or(&device.name)
}

pub(super) fn audio_device_display_name(device: &AudioDeviceInfoSerializable) -> String {
    audio_device_label_with_name(device, audio_device_name(device))
}

pub(super) fn audio_occupancy_label(
    i18n: &crate::i18n::I18n,
    device: &AudioDeviceInfoSerializable,
    viewer: lianyin_share::EndpointId,
) -> String {
    let occupant = device.occupancy.occupant_endpoint(device.endpoint_id.unwrap_or(viewer));
    match occupant {
        None if device.endpoint_id.is_none()
            && device.share_intent == lianyin_share::structs::player_state::LocalShareIntent::Private =>
        {
            i18n.t("settings-audio-sharing-private")
        }
        None => i18n.t("settings-audio-occupancy-free"),
        Some(endpoint) if endpoint == viewer => i18n.t("settings-audio-occupancy-self"),
        Some(_) => {
            let name = match &device.occupancy {
                DeviceOccupancy::OccupiedOther { owner_display_name, .. } => owner_display_name.as_str(),
                _ => device.client_name.as_deref().unwrap_or(&device.name),
            };
            let mut args = FluentArgs::new();
            args.set("name", name.to_string());
            i18n.t_args("settings-audio-occupancy-other", &args)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{audio_device_display_name, audio_device_name};
    use lianyin_share::{
        EndpointId,
        structs::player_state::{DeviceStatus, VolumeMode},
    };

    fn sample_remote_device() -> lianyin_share::structs::player_state::AudioDeviceInfoSerializable {
        lianyin_share::structs::player_state::AudioDeviceInfoSerializable {
            candidate_online: None,
            output_route_policy: None,
            id: "remote:peer:default".to_string(),
            name: "default".to_string(),
            nickname: Some("客厅音箱".to_string()),
            device_type: "Speaker".to_string(),
            sample_rate: None,
            channels: None,
            is_default: false,
            enabled: true,
            status: DeviceStatus::Connected,
            occupancy: lianyin_share::structs::player_state::DeviceOccupancy::Free,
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
                    .unwrap(),
            ),
            client_name: Some("mba".to_string()),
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
    fn remote_device_display_name_prefixes_client_name() {
        let device = sample_remote_device();

        assert_eq!(audio_device_display_name(&device), "mba:客厅音箱");
        assert_eq!(audio_device_name(&device), "客厅音箱");
    }

    #[test]
    fn local_device_display_name_keeps_existing_name() {
        let mut device = sample_remote_device();
        device.endpoint_id = None;
        device.client_name = None;

        assert_eq!(audio_device_display_name(&device), "客厅音箱");
        assert_eq!(audio_device_name(&device), "客厅音箱");
    }

    #[test]
    fn empty_nickname_falls_back_to_original_name() {
        let mut device = sample_remote_device();
        device.nickname = Some("   ".to_string());

        assert_eq!(audio_device_display_name(&device), "mba:default");
        assert_eq!(audio_device_name(&device), "default");
    }
}
