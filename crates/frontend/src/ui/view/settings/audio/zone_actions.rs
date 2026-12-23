use crate::{
    plugin::{
        AsyncTask,
        svg_icon::{ResSvgIcons, SvgIconsArc},
    },
    ui::{
        popup::PopupLayer,
        ui_event::{DevicesChanged, ZoneListChanged},
    },
};
use bevy::{
    ecs::world::CommandQueue,
    prelude::*,
    ui_widgets::{Activate, observe},
};
use lianyin_share::structs::{
    invoke::{DeleteZoneInvoke, InvokeSenderTrait, RenameZoneInvoke},
    player_state::{AudioDeviceInfoSerializable, DEFAULT_DEVICE_ID, DEFAULT_ZONE_ID, DeviceStatus, ZoneId, ZoneInfo},
    zone_control::ZoneTarget,
};
use std::collections::{HashMap, HashSet};
use ui_widget::{TapActivate, ThemeTextColor, tokens};

#[derive(Event, Clone)]
pub(crate) struct OpenZoneRenameDialog {
    pub(crate) zone_id: ZoneId,
    pub(crate) current_name: String,
}

#[derive(Component)]
pub(crate) struct ZoneRenameInput;

pub(crate) fn on_open_zone_rename_dialog(
    ev: On<OpenZoneRenameDialog>,
    mut commands: Commands,
    icons: Res<ResSvgIcons>,
    i18n: Res<crate::i18n::I18n>,
    popup_layers: Query<Entity, With<PopupLayer>>,
) {
    let Ok(popup_layer) = popup_layers.single() else {
        warn!("PopupLayer not found");
        return;
    };

    let zone_id = ev.zone_id.clone();
    let current_name = ev.current_name.clone();
    let title = i18n.t("settings-audio-zone-rename-title");
    let field_label = i18n.t("settings-audio-zone-rename-field");
    let placeholder = i18n.t("settings-audio-zone-rename-default");
    let cancel_label = i18n.t("cancel");
    let save_label = i18n.t("save");

    ui_widget::spawn_dialog_with_footer(
        &mut commands,
        popup_layer,
        title.as_str(),
        420.0,
        icons.icons.x(),
        SpawnWith(move |body: &mut ChildSpawner| {
            body.spawn(ui_widget::dialog_field(
                field_label.as_str(),
                (
                    ZoneRenameInput,
                    ui_widget::text_input_with_props(ui_widget::TextInputProps {
                        placeholder,
                        initial_value: current_name,
                        ..crate::ui::widget::user_text_input::required_name()
                    }),
                ),
            ));
        }),
        Some(SpawnWith(move |footer: &mut ChildSpawner| {
            footer.spawn((
                ui_widget::design_system::labelled_button(
                    (cancel_label).into(),
                    ui_widget::design_system::ButtonKind::Secondary,
                    None,
                ),
                observe(|ev: On<Activate>, mut commands: Commands| {
                    commands.trigger(ui_widget::RequestDialogClose { entity: ev.entity });
                }),
            ));
            footer.spawn((
                ui_widget::design_system::labelled_button(
                    (save_label).into(),
                    ui_widget::design_system::ButtonKind::Primary,
                    None,
                ),
                observe(
                    move |ev: On<Activate>,
                          mut commands: Commands,
                          form: crate::ui::view::settings::dialog_form::DialogForm,
                          i18n: Res<crate::i18n::I18n>| {
                        let Some(text_input) = form.text(ev.entity) else {
                            return;
                        };
                        let Ok(name) = lianyin_share::user_text::normalize_required_name(text_input) else {
                            crate::ui::widget::user_text_input::show_invalid_warning(&mut commands, &i18n);
                            return;
                        };

                        let zone_id = zone_id.clone();
                        let button = ev.event_target();
                        commands.entity(button).insert(bevy::ui::InteractionDisabled);
                        commands.trigger(AsyncTask::spawn(async move |ivk| {
                            let result = ivk.rename_zone(RenameZoneInvoke { zone_id, name }).await;
                            let mut queue = CommandQueue::default();
                            queue.push(move |world: &mut World| {
                                if world.get_entity(button).is_err() {
                                    return;
                                }
                                world.entity_mut(button).remove::<bevy::ui::InteractionDisabled>();
                                if result.is_ok() {
                                    world.trigger(ui_widget::RequestDialogClose { entity: button });
                                } else {
                                    world.trigger(crate::ui::ui_event::WarningEvent {
                                        i18n_key: "zone-clients-operation-failed".into(),
                                        args: Default::default(),
                                    });
                                }
                            });
                            Ok(queue)
                        }));
                    },
                ),
            ));
        })),
    );
}

#[derive(Event)]
pub(crate) struct OpenZoneOutputPicker(
    pub(crate) lianyin_share::structs::zone_control::ZoneTarget,
    pub(crate) Option<Entity>,
);

#[derive(Component)]
pub(in crate::ui::view::settings) struct ZoneOutputPicker {
    target: lianyin_share::structs::zone_control::ZoneTarget,
    loaded: bool,
    refreshing: bool,
    dirty: bool,
}

#[derive(Component)]
struct ZoneOutputPickerMessage(&'static str);

pub(crate) fn open_zone_output_picker(
    event: On<OpenZoneOutputPicker>,
    cache: Option<Res<crate::ui::player_state_cache::PlayerStateCache>>,
    mut commands: Commands,
    popup: Query<Entity, With<PopupLayer>>,
    icons: Res<ResSvgIcons>,
    i18n: Res<crate::i18n::I18n>,
) {
    let Ok(layer) = popup.single() else { return };
    let target = event.0.clone();
    let subtitle = cache
        .as_ref()
        .and_then(|cache| cache.zone_roster.get(&target.zone_id).cloned())
        .unwrap_or_else(|| i18n.t("zone-clients-details"));
    let icons = icons.icons.clone();
    let i18n = i18n.clone();
    let source = event.1;
    commands.queue(move |world: &mut World| {
        let context = crate::ui::widget::zone_members::dialog_surface::context(world, layer, source);
        let Some(shell) = crate::ui::widget::zone_members::dialog_surface::spawn(
            world,
            context,
            i18n.t("settings-audio-zone-add-output"),
            subtitle,
            "zone-output-picker",
        ) else {
            return;
        };
        let content = world
            .spawn((
                Name::new("ZoneOutputPickerContent"),
                ZoneOutputPicker {
                    target: target.clone(),
                    loaded: false,
                    refreshing: true,
                    dirty: false,
                },
                Node::default(),
                bevy_flair::prelude::ClassList::new("zone-output-picker-content"),
                ChildOf(shell.body),
            ))
            .id();
        show_zone_output_picker_message(world, content, "zone-clients-loading", &i18n);
        refresh_zone_output_picker(&mut world.commands(), content, target, icons, i18n);
    });
}

pub(in crate::ui::view::settings) fn on_devices_changed_zone_output_picker(
    _event: On<DevicesChanged>,
    mut pickers: Query<(Entity, &mut ZoneOutputPicker)>,
    icons: Option<Res<ResSvgIcons>>,
    i18n: Option<Res<crate::i18n::I18n>>,
    mut commands: Commands,
) {
    let (Some(icons), Some(i18n)) = (icons, i18n) else {
        return;
    };
    refresh_open_zone_output_pickers(&mut pickers, &icons.icons, &i18n, &mut commands);
}

pub(in crate::ui::view::settings) fn on_zone_list_changed_zone_output_picker(
    _event: On<ZoneListChanged>,
    mut pickers: Query<(Entity, &mut ZoneOutputPicker)>,
    icons: Option<Res<ResSvgIcons>>,
    i18n: Option<Res<crate::i18n::I18n>>,
    mut commands: Commands,
) {
    let (Some(icons), Some(i18n)) = (icons, i18n) else {
        return;
    };
    refresh_open_zone_output_pickers(&mut pickers, &icons.icons, &i18n, &mut commands);
}

fn refresh_open_zone_output_pickers(
    pickers: &mut Query<(Entity, &mut ZoneOutputPicker)>,
    icons: &SvgIconsArc,
    i18n: &crate::i18n::I18n,
    commands: &mut Commands,
) {
    for (content, mut picker) in pickers.iter_mut() {
        if picker.refreshing {
            if !picker.dirty {
                picker.dirty = true;
            }
            continue;
        }
        picker.refreshing = true;
        refresh_zone_output_picker(commands, content, picker.target.clone(), icons.clone(), i18n.clone());
    }
}

fn refresh_zone_output_picker(
    commands: &mut Commands,
    content: Entity,
    target: lianyin_share::structs::zone_control::ZoneTarget,
    icons: SvgIconsArc,
    i18n: crate::i18n::I18n,
) {
    commands.queue(move |world: &mut World| {
        let read = crate::display_invalidation::DisplayRead::devices(world);
        world.commands().trigger(AsyncTask::spawn(async move |ivk| {
            let loaded = futures_util::try_join!(ivk.get_all_zones(), ivk.get_output_devices());
            let mut cq = CommandQueue::default();
            cq.push(move |world: &mut World| {
                let Some(mut picker) = world.get_mut::<ZoneOutputPicker>(content) else {
                    return;
                };
                if picker.dirty {
                    picker.dirty = false;
                    let next_target = picker.target.clone();
                    drop(picker);
                    refresh_zone_output_picker(&mut world.commands(), content, next_target, icons, i18n);
                    return;
                }
                picker.refreshing = false;
                if !read.is_current() {
                    return;
                }
                let was_loaded = picker.loaded;
                if loaded.is_ok() && !was_loaded {
                    picker.loaded = true;
                }
                drop(picker);
                let Ok((zones, devices)) = loaded else {
                    if !was_loaded {
                        show_zone_output_picker_message(world, content, "zone-clients-unavailable", &i18n);
                    }
                    return;
                };
                super::zone_add_device::reconcile_requests(world, &zones);
                let Some(zone) = zones.iter().find(|zone| zone.id == target.zone_id) else {
                    show_zone_output_picker_message(world, content, "zone-clients-unavailable", &i18n);
                    return;
                };
                let candidates = available_zone_outputs(&target, zone, &zones, devices);
                update_zone_output_picker_rows(world, content, &target, candidates, &icons, &i18n);
            });
            Ok(cq)
        }));
    });
}

fn show_zone_output_picker_message(world: &mut World, content: Entity, key: &'static str, i18n: &crate::i18n::I18n) {
    let unchanged = world.get::<Children>(content).is_some_and(|children| {
        children.len() == 1
            && children
                .iter()
                .next()
                .and_then(|entity| world.get::<ZoneOutputPickerMessage>(entity))
                .is_some_and(|message| message.0 == key)
    });
    if unchanged {
        return;
    }
    crate::ui::widget::zone_members::dialog_surface::prepare_subtree_removal(world, content);
    world.entity_mut(content).despawn_children();
    world.entity_mut(content).with_children(|rows| {
        rows.spawn((
            ZoneOutputPickerMessage(key),
            Text::new(i18n.t(key)),
            Node::default(),
            bevy_flair::prelude::ClassList::new("zone-detail-message"),
        ));
    });
}

fn available_zone_outputs(
    target: &ZoneTarget,
    zone: &ZoneInfo,
    zones: &[ZoneInfo],
    devices: Vec<AudioDeviceInfoSerializable>,
) -> Vec<AudioDeviceInfoSerializable> {
    if zone.id == DEFAULT_ZONE_ID {
        return Vec::new();
    }
    let mut candidates = devices
        .into_iter()
        .filter(|device| {
            should_show_available_zone_device_entry(zones, &zone.id, &device.id)
                && device.visible_as_zone_candidate()
                && !zone.devices.contains(&device.id)
        })
        .collect::<Vec<_>>();
    let viewer = target.host_endpoint_id;
    candidates.sort_by_key(|device| {
        !device.enabled
            || (device.status == DeviceStatus::Disconnected && !device.is_unavailable_remote_default_output())
            || device
                .occupancy
                .is_occupied_by_other(device.endpoint_id.unwrap_or(viewer), viewer)
    });
    candidates
}

fn update_zone_output_picker_rows(
    world: &mut World,
    content: Entity,
    target: &ZoneTarget,
    candidates: Vec<AudioDeviceInfoSerializable>,
    icons: &SvgIconsArc,
    i18n: &crate::i18n::I18n,
) {
    if candidates.is_empty() {
        show_zone_output_picker_message(world, content, "settings-audio-zone-no-candidates", i18n);
        return;
    }
    let previous = world
        .get::<Children>(content)
        .map(|children| children.iter().collect::<Vec<_>>())
        .unwrap_or_default();
    let mut existing = previous
        .iter()
        .filter_map(|entity| {
            let badge = world.get::<super::zone_add_device::AddDeviceBadgeView>(*entity)?;
            Some(((badge.id.clone(), badge.instance.clone()), *entity))
        })
        .collect::<HashMap<_, _>>();
    let count = candidates.len();
    let viewer = target.host_endpoint_id;
    let mut ordered = Vec::with_capacity(count);
    for (index, device) in candidates.into_iter().enumerate() {
        let old = existing.remove(&(device.id.clone(), device.device_instance_id.clone()));
        let row = if let Some(row) =
            old.filter(|entity| super::zone_add_device::patch_add_device_badge(world, *entity, viewer, &device, i18n))
        {
            row
        } else {
            let Some(row) = super::zone_add_device::spawn_native_add_device_badge(
                world,
                viewer,
                device,
                target.zone_id.clone(),
                icons.clone(),
                i18n.clone(),
                None,
            ) else {
                continue;
            };
            row
        };
        let border = if index + 1 == count { Val::ZERO } else { Val::Px(1.0) };
        if let Some(mut node) = world.get_mut::<Node>(row)
            && node.border.bottom != border
        {
            node.border.bottom = border;
        }
        ordered.push(row);
    }
    if previous != ordered {
        let retained: HashSet<_> = ordered.iter().copied().collect();
        for entity in previous.into_iter().filter(|entity| !retained.contains(entity)) {
            crate::ui::widget::zone_members::dialog_surface::prepare_subtree_removal(world, entity);
            world.despawn(entity);
        }
        world.entity_mut(content).replace_children(&ordered);
    }
}

pub(super) fn zone_add_device_warning_from_error_message(message: &str) -> Option<(String, HashMap<String, String>)> {
    if let Some((_, zone)) = message
        .strip_prefix("Device ")
        .and_then(|rest| rest.split_once(" already bound to zone "))
    {
        return Some((
            "device-already-bound".to_string(),
            HashMap::from([("zone".to_string(), zone.to_string())]),
        ));
    }

    match message {
        "zone_remote_sys_grouping_denied" => Some((
            "settings-audio-zone-remote-sys-grouping-denied".to_string(),
            HashMap::new(),
        )),
        "zone_remote_hw_control_denied" => Some((
            "settings-audio-zone-remote-hw-control-denied".to_string(),
            HashMap::new(),
        )),
        _ => None,
    }
}

pub(super) fn should_show_available_zone_device_entry(all_zones: &[ZoneInfo], zone_id: &str, device_id: &str) -> bool {
    !all_zones.iter().any(|zone| {
        if zone.id == zone_id || !zone.devices.iter().any(|bound_device_id| bound_device_id == device_id) {
            return false;
        }

        device_id != DEFAULT_DEVICE_ID || zone.id != DEFAULT_ZONE_ID
    })
}

#[cfg(test)]
mod tests {
    use super::super::zone_preferences::save_zone_preference;
    use lianyin_share::structs::player_state::ZonePreference;
    fn accepted_mode(zone_id: &str, preference: ZonePreference) -> SetZonePreferenceOutcome {
        let ZonePreference::Transport(mode) = preference else {
            panic!("unexpected preference")
        };
        SetZonePreferenceOutcome::Accepted {
            snapshot: lianyin_share::structs::player_state::ZoneSyncSnapshot {
                zone_id: zone_id.into(),
                transport_preference: mode,
                source_preference: Default::default(),
                ..Default::default()
            },
            issues: Vec::new(),
        }
    }
    use super::{
        OpenZoneRenameDialog, ZoneRenameInput, on_open_zone_rename_dialog, should_show_available_zone_device_entry,
        zone_add_device_warning_from_error_message,
    };
    use crate::invoke_sender::InvokeSender;
    use crate::{
        i18n::build_i18n,
        plugin::svg_icon::{Icons, ResSvgIcons},
        ui::popup::PopupLayer,
    };
    use bevy::{asset::AssetPlugin, prelude::*};
    use bevy_resvg::vector::asset::SvgAsset;
    use lianyin_share::structs::invoke::{Ivk, SetZonePreferenceOutcome, SetZonePreferenceRejectReason};
    use lianyin_share::structs::player_state::{
        DEFAULT_DEVICE_ID, DEFAULT_ZONE_ID, PlaybackState, ZoneControlAuthoritySnapshot, ZoneControlAuthorityState,
        ZoneInfo, ZoneTransportPreference,
    };
    use tokio::sync::mpsc;
    use tokio::time::{Duration, timeout};

    fn zone(id: &str, devices: &[&str]) -> ZoneInfo {
        ZoneInfo {
            id: id.to_string(),
            name: id.to_string(),
            playback_state: PlaybackState::Stopped,
            current_track: None,
            volume: 1.0,
            devices: devices.iter().map(|device_id| (*device_id).to_string()).collect(),
            output_device_names: Default::default(),
            sort_order: 0,
        }
    }

    // T2: one confirmation -> commit receipt; no window or backend IO.
    #[tokio::test]
    async fn zone_audio_ux_delete_only_closes_its_confirmation_after_commit() {
        use crate::plugin::AsyncTask;
        use bevy::ui_widgets::{Activate, Button};
        #[derive(Default, Resource)]
        struct Tasks(Vec<AsyncTask>);
        let mut app = App::new();
        app.add_plugins((
            MinimalPlugins,
            AssetPlugin::default(),
            bevy::scene::ScenePlugin,
            bevy::input::InputPlugin,
            bevy::input_focus::InputFocusPlugin,
            bevy::ui_widgets::ButtonPlugin,
            bevy::ui_widgets::MenuPlugin,
            ui_widget::design_system::DesignSystemPlugin,
            ui_widget::DialogPlugin,
            ui_widget::DragGuardPlugin,
        ));
        app.init_resource::<Assets<Image>>()
            .init_asset::<SvgAsset>()
            .init_resource::<Tasks>();
        let server = app.world().resource::<AssetServer>().clone();
        app.insert_resource(ResSvgIcons {
            icons: Icons::new(server),
        })
        .insert_resource(build_i18n("en"))
        .add_observer(super::open_zone_delete_dialog)
        .add_observer(|mut ev: On<AsyncTask>, mut tasks: ResMut<Tasks>| tasks.0.push(AsyncTask(ev.0.take())));
        let world = app.world_mut();
        world.spawn((PopupLayer, Node::default()));
        world.trigger(super::OpenZoneDeleteDialog {
            id: "target-room".to_owned(),
            name: "target-room".to_owned(),
        });
        world.flush();
        let original = world
            .query_filtered::<Entity, With<ui_widget::DialogOverlay>>()
            .single(world)
            .expect("one request opens exactly one deletion confirmation");
        let label = world.resource::<crate::i18n::I18n>().t("settings-audio-zone-delete");
        let text = world
            .query::<(Entity, &Text)>()
            .iter(world)
            .find(|(entity, text)| {
                text.0 == label
                    && std::iter::successors(Some(*entity), |entity| {
                        world.get::<ChildOf>(*entity).map(ChildOf::parent)
                    })
                    .any(|entity| entity == original)
            })
            .unwrap()
            .0;
        let button = std::iter::successors(Some(text), |e| world.get::<ChildOf>(*e).map(ChildOf::parent))
            .find(|e| world.get::<Button>(*e).is_some())
            .unwrap();
        let other = world.spawn(ui_widget::dialog_overlay_bundle()).id();
        for committed in [false, true] {
            world.trigger(Activate { entity: button });
            world.flush();
            assert!(world.get::<bevy::ui::InteractionDisabled>(button).is_some());
            let mut task = world.resource_mut::<Tasks>().0.pop().unwrap();
            let (ivk_tx, mut receiver) = mpsc::channel(1);
            let run = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx }));
            let Ivk::DeleteZone(reply, params) = receiver.recv().await.unwrap() else {
                panic!("expected deletion")
            };
            assert_eq!(params.zone_id, "target-room");
            reply
                .send(if committed {
                    Ok(())
                } else {
                    Err(anyhow::anyhow!("synthetic failure"))
                })
                .unwrap();
            run.await.unwrap().unwrap().apply(world);
            world.flush();
            assert_eq!(world.get_entity(original).is_err(), committed);
            assert!(world.get_entity(other).is_ok());
            assert!(world.get::<bevy::ui::InteractionDisabled>(button).is_none());
        }
    }

    // T2: the real observer, Invoke dispatch and add action must work when no
    // settings page exists; a pure candidate-filter test cannot detect that boundary.
    #[tokio::test]
    async fn output_picker_removes_successfully_added_device_without_settings_page() {
        use crate::plugin::AsyncTask;
        use crate::ui::view::settings::audio::zone_add_device::AddDeviceRequests;
        use lianyin_share::structs::zone_control::ZoneOutputJoinOutcome;
        use ui_widget::TapActivate;
        #[derive(Resource, Default)]
        struct Tasks(Vec<AsyncTask>);
        const SPEAKER: &str = "remote:0101010101010101010101010101010101010101010101010101010101010101:speaker";
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default(), bevy::scene::ScenePlugin));
        app.init_resource::<Assets<Image>>().init_asset::<SvgAsset>();
        app.init_resource::<Tasks>().init_resource::<AddDeviceRequests>();
        app.init_resource::<bevy::input_focus::InputFocus>();
        app.insert_resource(build_i18n("en"));
        let asset_server = app.world().resource::<AssetServer>().clone();
        app.insert_resource(ResSvgIcons {
            icons: Icons::new(asset_server),
        });
        app.world_mut().spawn((PopupLayer, Node::default()));
        app.add_plugins(crate::ui::view::settings::SettingsPlugin);
        app.add_observer(|mut event: On<AsyncTask>, mut tasks: ResMut<Tasks>| tasks.0.push(AsyncTask(event.0.take())));
        let target = crate::zone_test_support::target("zone-a");
        app.world_mut().trigger(super::OpenZoneOutputPicker(target, None));
        app.world_mut().flush();
        assert!(
            app.world_mut()
                .query::<&Text>()
                .iter(app.world())
                .any(|text| text.0 == "Loading…")
        );
        let mut task = app.world_mut().resource_mut::<Tasks>().0.pop().unwrap();
        let (ivk_tx, mut rx) = mpsc::channel(4);
        let run = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx }));
        for _ in 0..2 {
            match timeout(Duration::from_secs(2), rx.recv()).await.unwrap().unwrap() {
                Ivk::GetAllZones(reply) => reply.send(Ok(vec![zone("zone-a", &[])])).unwrap(),
                Ivk::GetOutputDevices(reply) => {
                    let device = serde_json::from_value(serde_json::json!({
                        "id": SPEAKER, "candidate_online": true, "endpoint_id": "0101010101010101010101010101010101010101010101010101010101010101", "name": "Speaker", "device_type": "Speaker",
                        "is_default": false, "status": "Connected", "current_zone_id": ""
                    }))
                    .unwrap();
                    let other = serde_json::from_value(serde_json::json!({
                        "id": "other", "name": "Other speaker", "device_type": "Speaker",
                        "is_default": false, "status": "Connected", "current_zone_id": ""
                    }))
                    .unwrap();
                    let stable = serde_json::from_value(serde_json::json!({
                        "id": "stable", "name": "Stable speaker", "device_type": "Speaker",
                        "is_default": false, "status": "Connected", "current_zone_id": ""
                    }))
                    .unwrap();
                    reply.send(Ok(vec![device, other, stable])).unwrap();
                }
                _ => panic!("picker must use the existing zone and output reads"),
            }
        }
        run.await.unwrap().unwrap().apply(app.world_mut());
        app.world_mut().flush();
        let mut current = app
            .world_mut()
            .query::<(Entity, &Text)>()
            .iter(app.world())
            .find(|(_, text)| text.0 == "Speaker")
            .unwrap()
            .0;
        while app.world().get::<bevy::ui_widgets::Button>(current).is_none() {
            current = app.world().get::<ChildOf>(current).unwrap().parent();
        }
        let dialog = app
            .world_mut()
            .query_filtered::<Entity, With<ui_widget::DialogContainer>>()
            .single(app.world())
            .unwrap();
        app.world_mut()
            .resource_mut::<bevy::input_focus::InputFocus>()
            .set(current, bevy::input_focus::FocusCause::Pressed);
        let other_label = app
            .world_mut()
            .query::<(Entity, &Text)>()
            .iter(app.world())
            .find(|(_, text)| text.0 == "Other speaker")
            .map(|(entity, _)| entity)
            .unwrap();
        let stable_label = app
            .world_mut()
            .query::<(Entity, &Text)>()
            .iter(app.world())
            .find(|(_, text)| text.0 == "Stable speaker")
            .map(|(entity, _)| entity)
            .unwrap();
        for consent in [false, true] {
            app.world_mut().trigger(TapActivate { entity: current });
            app.world_mut().flush();
            assert_eq!(app.world().resource::<Tasks>().0.len(), 1);
            let mut add_task = app.world_mut().resource_mut::<Tasks>().0.pop().unwrap();
            let (ivk_tx, mut rx) = mpsc::channel(4);
            let run = tokio::spawn(add_task.0.take().unwrap()(InvokeSender { ivk_tx }));
            let Ivk::AddDeviceToZone(reply, params) =
                timeout(Duration::from_secs(2), rx.recv()).await.unwrap().unwrap()
            else {
                panic!("add must submit the selected output directly");
            };
            assert_eq!(params.zone_id, "zone-a");
            assert_eq!(params.device_id, SPEAKER);
            assert_eq!(params.allow_provider_view, consent);
            reply
                .send(Ok(if consent {
                    ZoneOutputJoinOutcome::Attached
                } else {
                    ZoneOutputJoinOutcome::ProviderJoinConsentRequired
                }))
                .unwrap();
            run.await.unwrap().unwrap().apply(app.world_mut());
            app.world_mut().flush();
            if !consent {
                assert!(app.world().resource::<Tasks>().0.is_empty());
                assert!(app.world().get_entity(current).is_ok());
            }
        }

        app.world_mut().trigger(crate::ui::ui_event::DevicesChanged);
        app.world_mut().trigger(crate::ui::ui_event::ZoneListChanged {
            zones: vec![zone("zone-a", &[SPEAKER])],
        });
        app.world_mut().flush();
        assert_eq!(
            app.world().resource::<Tasks>().0.len(),
            1,
            "repeated notifications must not start duplicate in-flight reads"
        );
        for round in 0..2 {
            let mut refresh = app
                .world_mut()
                .resource_mut::<Tasks>()
                .0
                .pop()
                .expect("dirty in-flight refresh must be followed by one fresh read");
            let (ivk_tx, mut rx) = mpsc::channel(4);
            let run = tokio::spawn(refresh.0.take().unwrap()(InvokeSender { ivk_tx }));
            for _ in 0..2 {
                match timeout(Duration::from_secs(2), rx.recv()).await.unwrap().unwrap() {
                    Ivk::GetAllZones(reply) => {
                        let members = if round == 0 { &[][..] } else { &[SPEAKER][..] };
                        reply.send(Ok(vec![zone("zone-a", members)])).unwrap();
                    }
                    Ivk::GetOutputDevices(reply) => {
                        let devices = [SPEAKER, "other", "stable"]
                            .into_iter()
                            .map(|id| {
                                serde_json::from_value(serde_json::json!({
                                    "id": id, "candidate_online": true,
                                    "name": match (id, round) {
                                        (SPEAKER, _) => "Speaker",
                                        ("other", 0) => "Stale name",
                                        ("other", _) => "Updated speaker",
                                        _ => "Stable speaker",
                                    },
                                    "device_type": "Speaker", "is_default": false,
                                    "status": if id == "other" && round == 1 { "Disconnected" } else { "Connected" },
                                    "current_zone_id": ""
                                }))
                                .unwrap()
                            })
                            .collect();
                        reply.send(Ok(devices)).unwrap();
                    }
                    _ => panic!("picker refresh must read zones and outputs"),
                }
            }
            run.await.unwrap().unwrap().apply(app.world_mut());
            app.world_mut().flush();
            if round == 0 {
                assert_eq!(
                    app.world().get::<Text>(other_label).unwrap().0,
                    "Other speaker",
                    "an invalidated read must not overwrite the current list"
                );
                assert_eq!(app.world().resource::<Tasks>().0.len(), 1);
            }
        }
        let labels = app
            .world_mut()
            .query::<&Text>()
            .iter(app.world())
            .map(|text| text.0.clone())
            .collect::<Vec<_>>();
        assert!(
            !labels.iter().any(|text| text == "Speaker"),
            "added output must leave the list"
        );
        let focused = app
            .world()
            .resource::<bevy::input_focus::InputFocus>()
            .get()
            .expect("removing the focused candidate must retain keyboard focus");
        assert!(
            app.world().get_entity(focused).is_ok(),
            "focus must leave the removed output row before recycling"
        );
        let mut parents = app.world_mut().query::<&ChildOf>();
        assert!(
            focused == dialog
                || parents
                    .query(app.world())
                    .iter_ancestors(focused)
                    .any(|parent| parent == dialog),
            "the retained focus must belong to the same picker"
        );
        assert!(
            labels.iter().any(|text| text == "Updated speaker"),
            "remaining output reflects its current name"
        );
        assert_eq!(
            app.world().get::<Text>(other_label).unwrap().0,
            "Updated speaker",
            "metadata changes update the existing row"
        );
        let mut other_button = other_label;
        while app.world().get::<bevy::ui_widgets::Button>(other_button).is_none() {
            other_button = app.world().get::<ChildOf>(other_button).unwrap().parent();
        }
        use bevy::ecs::system::RunSystemOnce;
        app.world_mut()
            .run_system_once(super::super::zone_add_device::sync_add_device_badges)
            .unwrap();
        assert!(
            app.world().get::<bevy::ui::InteractionDisabled>(other_button).is_some(),
            "the existing row must reflect that the output disconnected"
        );
        assert_eq!(
            app.world().get::<Text>(stable_label).unwrap().0,
            "Stable speaker",
            "unaffected rows remain mounted"
        );
        app.world_mut()
            .resource_mut::<bevy::input_focus::InputFocus>()
            .set(other_button, bevy::input_focus::FocusCause::Pressed);
        let content = app
            .world_mut()
            .query_filtered::<Entity, With<super::ZoneOutputPicker>>()
            .single(app.world())
            .unwrap();
        // The empty transition uses the same real renderer, without another IO fixture.
        super::show_zone_output_picker_message(
            app.world_mut(),
            content,
            "settings-audio-zone-no-candidates",
            &build_i18n("en"),
        );
        let focused = app.world().resource::<bevy::input_focus::InputFocus>().get().unwrap();
        assert!(
            app.world().get_entity(focused).is_ok(),
            "the final candidate must also hand off focus before the empty message"
        );
    }

    #[test]
    fn zone_rename_event_opens_dialog_with_current_name() {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default()));
        app.init_resource::<Assets<Image>>();
        app.init_asset::<SvgAsset>();
        app.insert_resource(build_i18n("en"));
        let asset_server = app.world().resource::<AssetServer>().clone();
        app.insert_resource(ResSvgIcons {
            icons: Icons::new(asset_server),
        });
        app.world_mut().spawn(PopupLayer);
        app.add_observer(on_open_zone_rename_dialog);

        app.world_mut().trigger(OpenZoneRenameDialog {
            zone_id: "zone-a".to_string(),
            current_name: "Living room".to_string(),
        });
        app.world_mut().flush();

        let mut inputs = app
            .world_mut()
            .query_filtered::<&ui_widget::TextInputValue, With<ZoneRenameInput>>();
        assert_eq!(inputs.single(app.world()).expect("zone rename input").0, "Living room");
    }

    #[tokio::test]
    async fn zone_transport_setting_targets_non_current_zone() {
        let authority = ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 41,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-current".to_string()),
            },
            summaries: Vec::new(),
        };

        let (ivk_tx, mut ivk_rx) = mpsc::channel(4);
        let sender = InvokeSender { ivk_tx };
        let task = tokio::spawn(async move {
            save_zone_preference(
                &sender,
                "zone-other".to_string(),
                ZonePreference::Transport(ZoneTransportPreference::Pcm),
            )
            .await
        });
        match timeout(Duration::from_millis(100), ivk_rx.recv())
            .await
            .expect("snapshot invoke timed out")
            .expect("snapshot invoke channel closed")
        {
            Ivk::GetControlAuthoritySnapshot(reply) => reply
                .send(Ok(lianyin_share::structs::emit::ControlAuthorityChangedMsg {
                    snapshot: authority.clone(),
                    publication_revision: 0,
                }))
                .expect("reply snapshot"),
            other => panic!("expected snapshot first, got {:?}", std::mem::discriminant(&other)),
        }
        match timeout(Duration::from_millis(100), ivk_rx.recv())
            .await
            .expect("set mode invoke timed out")
            .expect("set mode invoke channel closed")
        {
            Ivk::SetZonePreference(reply, params) => {
                assert_eq!(params.control_authority_revision, 41);
                assert_eq!(params.zone_id, "zone-other");
                assert_eq!(
                    params.preference,
                    ZonePreference::Transport(ZoneTransportPreference::Pcm)
                );
                reply
                    .send(Ok(accepted_mode(&params.zone_id, params.preference)))
                    .expect("reply set mode");
            }
            other => panic!("expected set mode second, got {:?}", std::mem::discriminant(&other)),
        }
        assert_eq!(
            timeout(Duration::from_millis(100), task)
                .await
                .expect("invoke workflow timed out")
                .expect("join invoke task")
                .expect("invoke workflow"),
            accepted_mode("zone-other", ZonePreference::Transport(ZoneTransportPreference::Pcm))
        );

        let (ivk_tx, mut ivk_rx) = mpsc::channel(4);
        let sender = InvokeSender { ivk_tx };
        let rejected = tokio::spawn(async move {
            save_zone_preference(
                &sender,
                "zone-other".to_string(),
                ZonePreference::Transport(ZoneTransportPreference::Pcm),
            )
            .await
        });
        match timeout(Duration::from_millis(100), ivk_rx.recv())
            .await
            .expect("rejected snapshot invoke timed out")
            .expect("rejected snapshot invoke channel closed")
        {
            Ivk::GetControlAuthoritySnapshot(reply) => reply
                .send(Ok(lianyin_share::structs::emit::ControlAuthorityChangedMsg {
                    snapshot: authority,
                    publication_revision: 0,
                }))
                .expect("reply rejected snapshot"),
            other => panic!("expected snapshot first, got {:?}", std::mem::discriminant(&other)),
        }
        match timeout(Duration::from_millis(100), ivk_rx.recv())
            .await
            .expect("rejected set mode invoke timed out")
            .expect("rejected set mode invoke channel closed")
        {
            Ivk::SetZonePreference(reply, _) => reply
                .send(Ok(SetZonePreferenceOutcome::Rejected {
                    reason: SetZonePreferenceRejectReason::StaleRevision,
                }))
                .expect("reply rejected set mode"),
            other => panic!("expected set mode second, got {:?}", std::mem::discriminant(&other)),
        }
        assert_eq!(
            timeout(Duration::from_millis(100), rejected)
                .await
                .expect("rejected invoke workflow timed out")
                .expect("join rejected invoke task")
                .expect("typed rejection"),
            SetZonePreferenceOutcome::Rejected {
                reason: SetZonePreferenceRejectReason::StaleRevision
            }
        );

        let (ivk_tx, mut ivk_rx) = mpsc::channel(2);
        let sender = InvokeSender { ivk_tx };
        let failed_refresh = tokio::spawn(async move {
            save_zone_preference(
                &sender,
                "zone-current".into(),
                ZonePreference::Transport(ZoneTransportPreference::Raw),
            )
            .await
        });
        match timeout(Duration::from_millis(100), ivk_rx.recv())
            .await
            .expect("failed snapshot invoke timed out")
            .expect("failed snapshot invoke channel closed")
        {
            Ivk::GetControlAuthoritySnapshot(reply) => drop(reply),
            other => panic!("expected snapshot, got {:?}", std::mem::discriminant(&other)),
        }
        assert!(
            timeout(Duration::from_millis(100), failed_refresh)
                .await
                .expect("failed refresh workflow timed out")
                .expect("join failed refresh")
                .is_err()
        );
        assert!(matches!(
            timeout(Duration::from_millis(20), ivk_rx.recv()).await,
            Err(_) | Ok(None)
        ));

        let (ivk_tx, mut ivk_rx) = mpsc::channel(2);
        let sender = InvokeSender { ivk_tx };
        let missing_authority = tokio::spawn(async move {
            save_zone_preference(
                &sender,
                "zone-current".into(),
                ZonePreference::Transport(ZoneTransportPreference::Pcm),
            )
            .await
        });
        match timeout(Duration::from_millis(100), ivk_rx.recv())
            .await
            .expect("missing authority snapshot invoke timed out")
            .expect("missing authority snapshot invoke channel closed")
        {
            Ivk::GetControlAuthoritySnapshot(reply) => reply
                .send(Ok(lianyin_share::structs::emit::ControlAuthorityChangedMsg {
                    snapshot: ZoneControlAuthoritySnapshot::default(),
                    publication_revision: 0,
                }))
                .expect("reply missing authority"),
            other => panic!("expected snapshot, got {:?}", std::mem::discriminant(&other)),
        }
        match timeout(Duration::from_millis(100), ivk_rx.recv())
            .await
            .expect("mode invoke without current authority timed out")
            .expect("mode invoke")
        {
            Ivk::SetZonePreference(reply, params) => {
                assert_eq!(params.control_authority_revision, 0);
                assert_eq!(params.zone_id, "zone-current");
                reply
                    .send(Ok(accepted_mode(&params.zone_id, params.preference)))
                    .expect("reply mode");
            }
            other => panic!(
                "expected explicit Zone mode request, got {:?}",
                std::mem::discriminant(&other)
            ),
        }
        assert_eq!(
            timeout(Duration::from_millis(100), missing_authority)
                .await
                .expect("missing authority workflow timed out")
                .expect("join missing authority")
                .expect("guard workflow"),
            accepted_mode("zone-current", ZonePreference::Transport(ZoneTransportPreference::Pcm))
        );
        assert!(matches!(
            timeout(Duration::from_millis(20), ivk_rx.recv()).await,
            Err(_) | Ok(None)
        ));

        let serialized_zone = serde_json::to_value(zone("zone-current", &[])).expect("serialize ZoneInfo");
        assert!(serialized_zone.get("authority").is_none());
    }

    #[test]
    fn available_entry_allows_default_device_for_first_non_default_zone() {
        let zones = vec![zone(DEFAULT_ZONE_ID, &[DEFAULT_DEVICE_ID]), zone("zone-2", &[])];

        assert!(should_show_available_zone_device_entry(
            &zones,
            "zone-2",
            DEFAULT_DEVICE_ID
        ));
    }

    #[test]
    fn available_entry_hides_default_device_when_other_non_default_zone_is_bound() {
        let zones = vec![
            zone(DEFAULT_ZONE_ID, &[DEFAULT_DEVICE_ID]),
            zone("zone-1", &[DEFAULT_DEVICE_ID]),
            zone("zone-2", &[]),
        ];

        assert!(!should_show_available_zone_device_entry(
            &zones,
            "zone-2",
            DEFAULT_DEVICE_ID
        ));
    }

    #[test]
    fn available_entry_hides_regular_device_when_bound_elsewhere() {
        let zones = vec![zone("zone-1", &["aaudio:2"]), zone("zone-2", &[])];

        assert!(!should_show_available_zone_device_entry(&zones, "zone-2", "aaudio:2"));
    }

    #[test]
    fn available_entry_allows_bound_device_for_same_zone() {
        let zones = vec![zone("zone-2", &["aaudio:2"]), zone("zone-1", &[])];

        assert!(should_show_available_zone_device_entry(&zones, "zone-2", "aaudio:2"));
    }

    #[test]
    fn zone_permission_error_maps_to_explainable_localized_message() {
        let (grouping_key, grouping_args) =
            zone_add_device_warning_from_error_message("zone_remote_sys_grouping_denied")
                .expect("SYS_GROUPING denial should map to a warning");
        let (control_key, control_args) = zone_add_device_warning_from_error_message("zone_remote_hw_control_denied")
            .expect("HW_CONTROL denial should map to a warning");

        assert_eq!(grouping_key, "settings-audio-zone-remote-sys-grouping-denied");
        assert!(grouping_args.is_empty());
        assert_eq!(control_key, "settings-audio-zone-remote-hw-control-denied");
        assert!(control_args.is_empty());
    }
}

#[derive(Event)]
pub(crate) struct OpenZoneDeleteDialog {
    pub(crate) id: ZoneId,
    pub(crate) name: String,
}

pub(crate) fn open_zone_delete_dialog(
    event: On<OpenZoneDeleteDialog>,
    mut commands: Commands,
    popup: Query<Entity, With<PopupLayer>>,
    icons: Res<ResSvgIcons>,
    i18n: Res<crate::i18n::I18n>,
) {
    let Ok(layer) = popup.single() else { return };
    let mut args = fluent_bundle::FluentArgs::new();
    args.set("name", event.name.clone());
    let title = i18n.t_args("settings-audio-zone-delete-confirm", &args);
    let body = i18n.t("settings-audio-zone-delete-desc");
    let cancel = i18n.t("cancel");
    let delete = i18n.t("settings-audio-zone-delete");
    let id = event.id.clone();
    ui_widget::spawn_dialog_with_footer(
        &mut commands,
        layer,
        &title,
        440.0,
        icons.icons.x(),
        SpawnWith(move |parent: &mut ChildSpawner| {
            parent.spawn((
                Text::new(body),
                TextFont {
                    font_size: bevy::text::FontSize::Px(14.0),
                    ..default()
                },
                ThemeTextColor(tokens::ZONE_SECONDARY),
            ));
        }),
        Some(SpawnWith(move |footer: &mut ChildSpawner| {
            footer.spawn((
                ui_widget::design_system::labelled_button(
                    (cancel).into(),
                    ui_widget::design_system::ButtonKind::Ghost,
                    None,
                ),
                observe(|event: On<TapActivate>, mut commands: Commands| {
                    commands.trigger(ui_widget::RequestDialogClose {
                        entity: event.event_target(),
                    });
                }),
            ));
            footer.spawn((
                ui_widget::design_system::labelled_button(
                    (delete).into(),
                    ui_widget::design_system::ButtonKind::Destructive,
                    None,
                ),
                observe(move |event: On<TapActivate>, mut commands: Commands| {
                    let button = event.event_target();
                    let id = id.clone();
                    commands.entity(button).insert(bevy::ui::InteractionDisabled);
                    commands.trigger(AsyncTask::spawn(async move |ivk| {
                        let result = ivk.delete_zone(DeleteZoneInvoke { zone_id: id }).await;
                        let mut queue = CommandQueue::default();
                        queue.push(move |world: &mut World| {
                            super::super::dialog_form::finish_submit(
                                world,
                                button,
                                result.is_err().then_some("settings-audio-zone-delete-failed"),
                            );
                        });
                        Ok(queue)
                    }));
                }),
            ));
        })),
    );
}
