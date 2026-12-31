//! The settings switch and the system resource edit the same capture configuration.
use bevy::{
    ecs::{
        lifecycle::HookContext,
        spawn::SpawnWith,
        world::{CommandQueue, DeferredWorld},
    },
    prelude::*,
    ui::{Checked, InteractionDisabled},
    ui_widgets::{ValueChange, observe},
};
use lianyin_share::structs::{
    audio_input::{AudioSourceLocation, LocalAudioCapture, LocalCaptureStatus},
    invoke::{InvokeSenderTrait, SaveAudioSourceInvoke},
};
use ui_widget::{Select, SelectOption, SelectProps, TapActivate, ThemeTextColor, design_system as ds, tokens};

use crate::{
    i18n::I18n,
    plugin::{AsyncTask, svg_icon::ResSvgIcons},
    ui::{popup::PopupLayer, ui_event::AudioSourcesChangedEvent, widget::setting_row::settings_row_with_switch},
};

#[derive(Component)]
#[component(on_add = mount_switch)]
pub(crate) struct CaptureSwitch;

#[derive(Component)]
struct CaptureZone;

#[derive(Component)]
struct CaptureSave;

#[derive(Component)]
pub(super) struct CaptureHint;

pub(crate) fn settings_row(i18n: &I18n) -> impl Bundle + use<> {
    settings_row_with_switch(
        i18n.t("capture-title"),
        "",
        (CaptureSwitch, InteractionDisabled, observe(toggle)),
        true,
    )
}

fn mount_switch(mut world: DeferredWorld, _: HookContext) {
    world.commands().queue(refresh_switch);
}

pub(super) fn changed(
    _: On<AudioSourcesChangedEvent>,
    switches: Query<&CaptureSwitch>,
    dialogs: Query<&CaptureHint>,
    mut commands: Commands,
) {
    if !switches.is_empty() || !dialogs.is_empty() {
        commands.queue(refresh_switch);
    }
}

fn refresh_switch(world: &mut World) {
    world.trigger(AsyncTask::spawn(|sender| async move {
        let snapshot = sender.get_local_audio_capture().await?;
        let enabled = enabled(&snapshot);
        let mut queue = CommandQueue::default();
        queue.push(move |world: &mut World| {
            let mut query = world.query_filtered::<Entity, With<CaptureSwitch>>();
            let entities = query.iter(world).collect::<Vec<_>>();
            for entity in entities {
                let mut control = world.entity_mut(entity);
                control.remove::<InteractionDisabled>();
                if enabled {
                    control.insert(Checked);
                } else {
                    control.remove::<Checked>();
                }
            }
            if matches!(
                snapshot.status,
                LocalCaptureStatus::Ready | LocalCaptureStatus::WaitingForZone
            ) && let Ok(choice) = world.query_filtered::<&Select, With<CaptureZone>>().single(world)
            {
                let message = world
                    .resource::<I18n>()
                    .t(hint(snapshot.status, choice.selected.is_some()));
                for mut label in world.query_filtered::<&mut Text, With<CaptureHint>>().iter_mut(world) {
                    **label = message.clone();
                }
                #[cfg(target_os = "windows")]
                if let Ok(mut button) = world
                    .query_filtered::<&mut Node, With<DownloadVirtualAudio>>()
                    .single_mut(world)
                {
                    button.display = Display::None;
                }
            }
        });
        Ok(queue)
    }));
}

fn enabled(snapshot: &LocalAudioCapture) -> bool {
    snapshot
        .source
        .as_ref()
        .is_some_and(|s| matches!(s.location, AudioSourceLocation::LocalCapture { enabled: true }))
}

fn toggle(event: On<ValueChange<bool>>, mut commands: Commands) {
    let entity = event.event_target();
    if event.value {
        commands.queue(move |world: &mut World| open(world, entity));
    } else {
        commands.entity(entity).insert(InteractionDisabled);
        commands.trigger(AsyncTask::spawn(move |sender| async move {
            let state = sender.get_local_audio_capture().await?;
            if let Some(source) = state.source {
                sender
                    .save_audio_source(SaveAudioSourceInvoke {
                        id: Some(source.id),
                        name: source.name,
                        default_zone_id: source.default_zone_id,
                        location: AudioSourceLocation::LocalCapture { enabled: false },
                    })
                    .await?;
            }
            let mut queue = CommandQueue::default();
            queue.push(refresh_switch);
            Ok(queue)
        }));
    }
}

pub(super) fn open(world: &mut World, opener: Entity) {
    world.trigger(AsyncTask::spawn(move |sender| async move {
        let capture = sender.get_local_audio_capture().await?;
        let zones = sender.get_all_zones().await?;
        let choices = zones.into_iter().map(|z| SelectOption::new(z.id, z.name)).collect();
        let mut queue = CommandQueue::default();
        queue.push(move |world: &mut World| {
            if world.get_entity(opener).is_ok()
                && world
                    .query_filtered::<Entity, With<CaptureZone>>()
                    .iter(world)
                    .next()
                    .is_none()
            {
                show(world, capture, choices);
            }
        });
        Ok(queue)
    }));
}

fn show(world: &mut World, capture: LocalAudioCapture, choices: Vec<SelectOption>) {
    let Ok(layer) = world.query_filtered::<Entity, With<PopupLayer>>().single(world) else {
        return;
    };
    let i18n = world.resource::<I18n>().clone();
    let close = (i18n.t("close"), world.resource::<ResSvgIcons>().icons.x());
    let title = i18n.t("capture-title");
    let zone = capture
        .source
        .as_ref()
        .and_then(|s| s.default_zone_id.clone())
        .filter(|id| choices.iter().any(|choice| &choice.value == id))
        .or_else(|| choices.first().map(|first| first.value.clone()));
    let has_zone = zone.is_some();
    let save_text = i18n.t(if enabled(&capture) {
        "resources-save"
    } else {
        "capture-enable"
    });
    ui_widget::spawn_dialog(
        &mut world.commands(),
        layer,
        &title,
        440.0,
        close,
        SpawnWith(move |body: &mut ChildSpawner| {
            body.spawn((
                Text::new(i18n.t("capture-description")),
                ThemeTextColor(tokens::TEXT_PRIMARY),
            ));
            body.spawn((
                Text::new(i18n.t("capture-output-zone")),
                ui_widget::ui_text_font(14.0),
                ThemeTextColor(tokens::TEXT_MUTED),
            ));
            body.spawn(ui_widget::select(
                SelectProps {
                    options: choices,
                    selected: zone,
                    placeholder: i18n.t("capture-choose-zone"),
                    ..default()
                },
                CaptureZone,
            ));
            body.spawn((
                CaptureHint,
                Text::new(i18n.t(hint(capture.status, has_zone))),
                ui_widget::ui_text_font(14.0),
                ThemeTextColor(tokens::TEXT_MUTED),
            ));
            #[cfg(target_os = "windows")]
            {
                let mut button = body.spawn((
                    DownloadVirtualAudio,
                    ds::labelled_button(i18n.t("capture-download-vb-cable"), ds::ButtonKind::Secondary, None),
                    observe(download_virtual_audio),
                ));
                if capture.status != LocalCaptureStatus::NeedsVirtualOutput
                    && let Some(mut node) = button.get_mut::<Node>()
                {
                    node.display = Display::None;
                }
            }
            let mut save = body.spawn((
                CaptureSave,
                ds::labelled_button(save_text, ds::ButtonKind::Primary, None),
                observe(save),
            ));
            if !has_zone {
                save.insert(InteractionDisabled);
            }
        }),
    );
}

fn hint(status: LocalCaptureStatus, has_zone: bool) -> &'static str {
    if !has_zone {
        return "capture-no-zone";
    }
    match status {
        LocalCaptureStatus::WaitingForZone => "capture-waiting-for-zone",
        LocalCaptureStatus::NeedsAudioSession => "capture-needs-session",
        LocalCaptureStatus::NeedsVirtualOutput => "capture-needs-virtual-output",
        LocalCaptureStatus::NeedsPermission => "capture-needs-permission",
        LocalCaptureStatus::Unsupported | LocalCaptureStatus::Unavailable => "capture-unavailable",
        _ if cfg!(target_os = "linux") => "capture-route-linux",
        _ if cfg!(target_os = "windows") => "capture-route-windows",
        _ => "capture-route-macos",
    }
}

fn save(event: On<TapActivate>, choices: Query<&Select, With<CaptureZone>>, i18n: Res<I18n>, mut commands: Commands) {
    let Ok(choice) = choices.single() else { return };
    let Some(zone) = choice.selected.clone() else { return };
    let confirm = event.event_target();
    commands.entity(confirm).insert(InteractionDisabled);
    let name = i18n.t("capture-source");
    commands.trigger(AsyncTask::spawn(move |sender| async move {
        let result = sender
            .save_audio_source(SaveAudioSourceInvoke {
                id: None,
                name,
                default_zone_id: Some(zone),
                location: AudioSourceLocation::LocalCapture { enabled: true },
            })
            .await;
        let status = if result.is_err() {
            Some(
                sender
                    .get_local_audio_capture()
                    .await
                    .map(|s| s.status)
                    .unwrap_or(LocalCaptureStatus::Unavailable),
            )
        } else {
            None
        };
        let mut queue = CommandQueue::default();
        queue.push(move |world: &mut World| {
            if world.get::<CaptureSave>(confirm).is_none() {
                return;
            }
            if let Some(status) = status {
                world.entity_mut(confirm).remove::<InteractionDisabled>();
                let message = world.resource::<I18n>().t(if status == LocalCaptureStatus::Ready {
                    "resources-action-failed"
                } else {
                    hint(status, true)
                });
                let mut labels = world.query_filtered::<&mut Text, With<CaptureHint>>();
                for mut label in labels.iter_mut(world) {
                    **label = message.clone();
                }
                #[cfg(target_os = "windows")]
                if status == LocalCaptureStatus::NeedsVirtualOutput {
                    let mut controls = world.query_filtered::<&mut Node, With<DownloadVirtualAudio>>();
                    for mut button in controls.iter_mut(world) {
                        button.display = Display::Flex;
                    }
                }
            } else {
                let overlay = std::iter::successors(Some(confirm), |entity| {
                    world.get::<ChildOf>(*entity).map(ChildOf::parent)
                })
                .find(|entity| world.get::<ui_widget::DialogOverlay>(*entity).is_some());
                if let Some(entity) = overlay {
                    world.trigger(ui_widget::RequestDialogClose { entity });
                }
            }
        });
        Ok(queue)
    }));
}

#[cfg(target_os = "windows")]
#[derive(Component)]
struct DownloadVirtualAudio;

#[cfg(target_os = "windows")]
fn download_virtual_audio(_: On<TapActivate>, mut commands: Commands) {
    if webbrowser::open("https://vb-audio.com/Cable/").is_err() {
        commands.trigger(crate::ui::ui_event::WarningEvent {
            i18n_key: "capture-vb-cable-download-failed".into(),
            args: default(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        invoke_sender::InvokeSender,
        plugin::{back_navigation::BackNavigationPlugin, svg_icon::Icons},
    };
    use bevy::{
        camera::RenderTarget,
        picking::pointer::{Location, PointerAction, PointerButton, PointerId, PointerInput},
        ui::GlobalZIndex,
    };
    use lianyin_share::structs::{
        invoke::Ivk,
        player_state::{DEFAULT_ZONE_ID, PlaybackState, ZoneInfo},
    };
    use ui_widget::SelectOptions;

    #[tokio::test]
    async fn capture_dialog_dropdown_opens_above_managed_modal_and_selects_custom_zone() {
        #[derive(Resource, Default)]
        struct OpenTask(Option<AsyncTask>);

        let mut app = crate::router_setup::test_support::normal_ui_layout_app_with_native_widgets();
        app.add_plugins(BackNavigationPlugin);
        app.insert_resource(crate::i18n::build_i18n("en"));
        let icons = Icons::new(app.world().resource::<AssetServer>().clone());
        app.insert_resource(ResSvgIcons { icons })
            .init_resource::<OpenTask>()
            .add_observer(|mut event: On<AsyncTask>, mut task: ResMut<OpenTask>| {
                task.0 = Some(AsyncTask(event.0.take()));
            });
        let world = app.world_mut();
        let camera = world.query_filtered::<Entity, With<Camera2d>>().single(world).unwrap();
        let layer = world
            .spawn((
                PopupLayer,
                Node {
                    width: percent(100),
                    height: percent(100),
                    ..default()
                },
                UiTargetCamera(camera),
            ))
            .id();
        let opener = world.spawn(ChildOf(layer)).id();
        open(world, opener);
        let task = world.resource_mut::<OpenTask>().0.take().unwrap().0.unwrap();
        let (ivk_tx, mut requests) = tokio::sync::mpsc::channel(1);
        let backend = async {
            let Some(Ivk::GetLocalAudioCapture(reply)) = requests.recv().await else {
                panic!("expected capture status request");
            };
            reply
                .send(Ok(LocalAudioCapture {
                    source: None,
                    status: LocalCaptureStatus::Off,
                }))
                .unwrap();
            let Some(Ivk::GetAllZones(reply)) = requests.recv().await else {
                panic!("expected the same live zone roster as Audio settings");
            };
            reply
                .send(Ok([(DEFAULT_ZONE_ID, "Default"), ("studio", "Studio")]
                    .into_iter()
                    .enumerate()
                    .map(|(order, (id, name))| ZoneInfo {
                        id: id.into(),
                        name: name.into(),
                        playback_state: PlaybackState::Stopped,
                        current_track: None,
                        volume: 1.0,
                        devices: vec![],
                        output_device_names: Default::default(),
                        sort_order: order as u32,
                    })
                    .collect()))
                .unwrap();
        };
        let (result, ()) = tokio::join!(task(InvokeSender { ivk_tx }), backend);
        result.unwrap().apply(world);
        world.flush();

        let mut choices = world.query_filtered::<&SelectOptions, With<CaptureZone>>();
        assert_eq!(
            choices.single(world).unwrap().0,
            [
                SelectOption::new(DEFAULT_ZONE_ID, "Default"),
                SelectOption::new("studio", "Studio")
            ]
        );
        app.finish();
        app.cleanup();
        for _ in 0..4 {
            app.update();
        }
        click_label(&mut app, camera, "Default");
        let world = app.world_mut();
        let modal = world
            .query_filtered::<Entity, With<ui_widget::DialogOverlay>>()
            .single(world)
            .unwrap();
        let (dropdown, z) = world
            .query::<(Entity, &Name, &GlobalZIndex)>()
            .iter(world)
            .find_map(|(entity, name, z)| (name.as_str() == "SelectDropdown").then_some((entity, z.0)))
            .expect("clicking the select creates a dropdown");
        assert!(
            z > world.get::<GlobalZIndex>(modal).unwrap().0,
            "dropdown layer {z} must be above the managed modal layer {}",
            world.get::<GlobalZIndex>(modal).unwrap().0,
        );
        assert!(ui_widget::design_system::request_top_overlay_close(world));
        world.flush();
        assert!(world.get_entity(dropdown).is_err(), "Back closes the dropdown first");
        assert!(world.get_entity(modal).is_ok());

        click_label(&mut app, camera, "Default");
        click_label(&mut app, camera, "Studio");
        let world = app.world_mut();
        let mut selected = world.query_filtered::<&Select, With<CaptureZone>>();
        assert_eq!(selected.single(world).unwrap().selected.as_deref(), Some("studio"));
    }

    fn click_label(app: &mut App, camera: Entity, label: &str) {
        let world = app.world_mut();
        let (_, node, transform) = world
            .query::<(&Text, &ComputedNode, &UiGlobalTransform)>()
            .iter(world)
            .find(|(text, node, _)| text.0 == label && node.size().cmpgt(Vec2::ZERO).all())
            .unwrap_or_else(|| panic!("expected a laid-out label for {label}"));
        let location = Location {
            target: world.get::<RenderTarget>(camera).unwrap().normalize(None).unwrap(),
            position: transform.translation * node.inverse_scale_factor,
        };
        for action in [
            PointerAction::Move { delta: Vec2::ZERO },
            PointerAction::Press(PointerButton::Primary),
            PointerAction::Release(PointerButton::Primary),
        ] {
            app.world_mut()
                .write_message(PointerInput::new(PointerId::Mouse, location.clone(), action));
            app.update();
        }
        app.update();
    }
}
