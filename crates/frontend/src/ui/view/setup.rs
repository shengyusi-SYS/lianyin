//! 初始化向导 UI
//!
//! 首次设备名称与条款页面。
//! 在 `SetupHost` 生命周期阶段展示，与后续步骤共用向导布局。

pub mod actions;
pub mod android_permissions;
pub(super) mod frame;
pub mod state;

use crate::router_setup::PageArgs;
use bevy::prelude::*;
use bevy::ui::InteractionDisabled;
use bevy::ui_widgets::{Activate, Button, observe};
use lianyin_share::structs::bootstrap::{
    SetupPermissionEffectiveStatus, SetupPermissionError, SetupPermissionIntent, SetupPermissionKind,
    SetupPermissionState, SetupPlatformPermissionStatus,
};
use lianyin_share::structs::lifecycle::SetupPhase;
use tracing::{info, warn};
use ui_widget::{TapActivate, TextInputValue};

use crate::BootstrapClientResource;
use crate::i18n::I18n;
use crate::lifecycle::{GuiLifecycleState, SetupPhaseResource};
use crate::plugin::{
    AsyncTask, DeferredTask,
    safe_area::{KeyboardOcclusion, SafeAreaFrame, SafeAreaInsets, SafeAreaObservationGate},
};
use crate::ui::ui_event::WarningEvent;

use self::state::{AndroidSetupPermissionRequest, SetupWizardState};
use super::privacy_policy::open_privacy_policy;

fn bluetooth_name_read_enabled(state: &SetupWizardState) -> bool {
    state.pending_identity_name.is_none() && state.android_permissions.pending.is_none()
}

fn begin_automatic_identity_name(state: &mut SetupWizardState) -> bool {
    if state.identity_name_attempted
        || (!state.display_name.is_empty()
            && state.snapshot.as_ref().is_none_or(|snapshot| {
                snapshot.display_name_source != lianyin_share::structs::identity::DisplayNameSource::Bootstrap
            }))
        || !bluetooth_name_read_enabled(state)
    {
        return false;
    }
    #[cfg(target_os = "android")]
    if lianyin_device_name::query_android_setup_permission_status("bluetooth_connect") != Ok(0) {
        return false;
    }
    state.identity_name_attempted = true;
    true
}

fn apply_identity_name_suggestion(world: &mut World, name: String) {
    let mut state = world.resource_mut::<SetupWizardState>();
    let pending = state.pending_identity_name.take();
    drop(state);
    let Some((owner, original)) = pending else { return };
    if name.trim().is_empty()
        || !world
            .get::<TextInputValue>(owner)
            .is_some_and(|value| value.0 == original)
    {
        return;
    }
    world.resource_mut::<SetupWizardState>().display_name = name.clone();
    apply_identity_name_to_inputs(world, name);
}

#[cfg(target_os = "android")]
pub(super) fn request_android_setup_permission(request_id: &str, generation: u64) -> Result<(), String> {
    use jni::{jni_sig, jni_str, objects::JObject, vm::JavaVM};

    let android_app = bevy::android::ANDROID_APP
        .get()
        .ok_or_else(|| "Android app is not initialized".to_string())?;
    let vm = unsafe { JavaVM::from_raw(android_app.vm_as_ptr() as *mut _) };
    let result = vm.attach_current_thread(|env| -> jni::errors::Result<()> {
        let activity = unsafe { JObject::from_raw(env, android_app.activity_as_ptr() as jni::sys::jobject) };
        let request_id = env.new_string(request_id)?;
        env.call_method(
            &activity,
            jni_str!("requestSetupPermission"),
            jni_sig!((request_id: java.lang.String, activity_generation: long) -> void),
            &[(&request_id).into(), (generation as jni::sys::jlong).into()],
        )?;
        Ok(())
    });
    std::mem::forget(vm);
    result.map_err(|err| format!("requestSetupPermission failed: {err}"))
}

fn apply_permission_intent_locally(state: &mut SetupWizardState, kind: SetupPermissionKind, allow: bool) {
    let session = state
        .snapshot
        .as_ref()
        .map(|snapshot| snapshot.setup_session_id.clone())
        .unwrap_or_else(|| "local-pending".to_string());
    let record = state
        .permission_records
        .entry(kind)
        .or_insert_with(|| SetupPermissionState::new(kind, session));
    if allow {
        record.user_intent = SetupPermissionIntent::Allow;
        record.effective_status = SetupPermissionEffectiveStatus::Pending;
    } else {
        record.user_intent = SetupPermissionIntent::Deny;
        record.effective_status = SetupPermissionEffectiveStatus::BlockedByUser;
        record.pending_android_request_id = None;
    }
}

fn mark_permission_request_failed_locally(
    state: &mut SetupWizardState,
    kind: SetupPermissionKind,
    error: SetupPermissionError,
) {
    let Some(record) = state.permission_records.get_mut(&kind) else {
        return;
    };
    if record.user_intent != SetupPermissionIntent::Allow
        || record.effective_status != SetupPermissionEffectiveStatus::Pending
    {
        return;
    }
    record.platform_status = SetupPlatformPermissionStatus::Unknown;
    record.effective_status = SetupPermissionEffectiveStatus::RequestFailed;
    record.pending_android_request_id = None;
    record.last_error = Some(error);
    state.android_permissions.pending = None;
}

fn apply_identity_name_to_inputs(world: &mut World, name: String) {
    for mut value in world
        .query_filtered::<&mut TextInputValue, With<IdentityNameInput>>()
        .iter_mut(world)
    {
        if value.0 != name {
            value.0.clone_from(&name);
        }
    }
}

fn set_button_disabled(commands: &mut Commands, entity: Entity, disabled: bool) {
    if disabled {
        commands.entity(entity).insert(InteractionDisabled);
    } else {
        commands.entity(entity).remove::<InteractionDisabled>();
    }
}

#[cfg(not(target_os = "android"))]
fn request_system_bluetooth_name(_generation: u64) -> Result<Option<String>, String> {
    Ok(Some(lianyin_device_name::system_device_name()))
}

#[cfg(target_os = "android")]
fn request_system_bluetooth_name(_generation: u64) -> Result<Option<String>, String> {
    Ok(None)
}

// ─── SetupContainer 标记组件 ──────────────────────────────

/// 初始化向导全屏容器的标记组件。
/// `sync_setup_step_ui` 通过此标记查找容器实体。
#[derive(Component)]
pub(crate) struct SetupContainer;

#[derive(Component)]
pub(crate) struct SetupSafeFrame;

#[derive(Component)]
pub(crate) struct SetupContentHost;

#[derive(Component)]
pub(crate) struct SetupOverlayHost;

#[derive(Component)]
pub(crate) struct SetupOverlaySafeFrame;

#[derive(Component)]
pub(crate) struct SetupDocModalOverlay(Entity);

#[derive(Event)]
pub(crate) struct DismissSetupDocModal;

#[derive(Resource, Default)]
struct SetupSubmissionGate {
    in_flight: bool,
}

/// Marker for the identity save button, used by the name draft system.
#[derive(Component)]
struct SaveContinueMarker;

#[derive(Component)]
struct IdentityViewport;

#[derive(Component)]
struct IdentityNameInput;

#[derive(Component)]
struct ReadBluetoothNameButton;

#[derive(Clone, PartialEq, Eq)]
struct SetupUiRenderKey {
    language: Option<String>,
    content_host: Entity,
    overlay_host: Entity,
}

pub(crate) fn setup_safe_frame(insets: SafeAreaInsets) -> impl Bundle {
    (
        SetupSafeFrame,
        SafeAreaFrame,
        SafeAreaObservationGate,
        Node {
            width: Val::Percent(100.0),
            flex_grow: 1.0,
            min_height: Val::Px(0.0),
            overflow: Overflow::clip(),
            padding: UiRect {
                left: Val::Px(insets.structural_left),
                right: Val::Px(insets.structural_right),
                top: Val::Px(0.0),
                bottom: Val::Px(0.0),
            },
            ..default()
        },
        if insets.initialized {
            Visibility::Visible
        } else {
            Visibility::Hidden
        },
    )
}

pub(crate) fn setup_content_host() -> impl Bundle {
    (
        SetupContentHost,
        Node {
            position_type: PositionType::Relative,
            width: Val::Percent(100.0),
            height: Val::Percent(100.0),
            flex_grow: 1.0,
            min_height: Val::Px(0.0),
            overflow: Overflow::clip(),
            ..default()
        },
    )
}

pub(crate) fn setup_overlay_host() -> impl Bundle {
    (
        SetupOverlayHost,
        Node {
            position_type: PositionType::Absolute,
            left: Val::Px(0.0),
            right: Val::Px(0.0),
            top: Val::Px(0.0),
            bottom: Val::Px(0.0),
            width: Val::Percent(100.0),
            height: Val::Percent(100.0),
            overflow: Overflow::clip(),
            ..default()
        },
        Pickable::IGNORE,
        GlobalZIndex(100),
    )
}

fn setup_overlay_safe_frame(insets: SafeAreaInsets) -> impl Bundle {
    (
        SetupOverlaySafeFrame,
        SafeAreaObservationGate,
        Node {
            position_type: PositionType::Absolute,
            left: Val::Px(0.0),
            right: Val::Px(0.0),
            top: Val::Px(0.0),
            bottom: Val::Px(0.0),
            width: Val::Percent(100.0),
            height: Val::Percent(100.0),
            display: Display::Flex,
            align_items: AlignItems::Center,
            justify_content: JustifyContent::Center,
            padding: UiRect {
                left: Val::Px(insets.structural_left + 24.0),
                right: Val::Px(insets.structural_right + 24.0),
                top: Val::Px(insets.structural_top + 24.0),
                bottom: Val::Px(insets.structural_bottom + 24.0),
            },
            ..default()
        },
        Pickable::IGNORE,
        if insets.initialized {
            Visibility::Visible
        } else {
            Visibility::Hidden
        },
    )
}

// ─── Plugin ─────────────────────────────────────────────────

/// Keep the appearance and draft of the name field current.
fn sync_identity_draft(
    text_input: Query<&TextInputValue, (With<IdentityNameInput>, Changed<TextInputValue>)>,
    mut wizard: ResMut<SetupWizardState>,
    save_btn: Query<Entity, With<SaveContinueMarker>>,
    mut commands: Commands,
) {
    let Ok(value) = text_input.single() else { return };
    if wizard.display_name != value.0 {
        wizard.identity_name_attempted = true;
        wizard.display_name.clone_from(&value.0);
    }
    let trimmed = value.0.trim();
    if let Ok(btn) = save_btn.single() {
        if trimmed.is_empty() {
            commands.entity(btn).insert(InteractionDisabled);
        } else {
            commands.entity(btn).remove::<InteractionDisabled>();
        }
    }
}

fn sync_read_bluetooth_name_button(
    state: Res<SetupWizardState>,
    buttons: Query<(Entity, Has<InteractionDisabled>), With<ReadBluetoothNameButton>>,
    mut commands: Commands,
) {
    if !state.is_changed() {
        return;
    }
    let disabled = !bluetooth_name_read_enabled(&state);
    for (entity, current) in buttons.iter() {
        if current != disabled {
            set_button_disabled(&mut commands, entity, disabled);
        }
    }
}

pub struct SetupViewPlugin;

impl Plugin for SetupViewPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<ui_widget::UiUpdateDemand>()
            .init_resource::<SetupWizardState>()
            .init_resource::<SetupSubmissionGate>()
            .add_systems(
                Update,
                (
                    sync_setup_step_ui.run_if(in_state(GuiLifecycleState::SetupHost)),
                    apply_setup_overlay_safe_frames.run_if(in_state(GuiLifecycleState::SetupHost)),
                    sync_identity_draft.run_if(in_state(GuiLifecycleState::SetupHost)),
                    sync_read_bluetooth_name_button.run_if(in_state(GuiLifecycleState::SetupHost)),
                ),
            );
        app.add_systems(
            PostUpdate,
            fit_identity_above_keyboard
                .run_if(in_state(GuiLifecycleState::SetupHost))
                .before(bevy::ui::UiSystems::Layout),
        )
        .add_observer(dismiss_setup_doc_modal);

        // Android permission bridge (no-op on non-Android)
        #[cfg(target_os = "android")]
        app.add_plugins(android_permissions::AndroidSetupPermissionPlugin);
    }
}

fn fit_identity_above_keyboard(
    keyboard: Option<Res<KeyboardOcclusion>>,
    insets: Res<SafeAreaInsets>,
    mut frames: Query<&mut Node, With<IdentityViewport>>,
) {
    // The setup shell already budgets its structural bottom spacer.
    let bottom = px((keyboard.as_deref().map_or(0.0, |keyboard| keyboard.0) - insets.structural_bottom).max(0.0));
    for mut node in &mut frames {
        if node.padding.bottom != bottom {
            node.padding.bottom = bottom;
        }
    }
}

fn apply_setup_overlay_safe_frames(
    insets: Res<SafeAreaInsets>,
    mut frames: Query<&mut Node, With<SetupOverlaySafeFrame>>,
) {
    for mut node in &mut frames {
        node.padding.left = Val::Px(insets.structural_left + 24.0);
        node.padding.right = Val::Px(insets.structural_right + 24.0);
        node.padding.top = Val::Px(insets.structural_top + 24.0);
        node.padding.bottom = Val::Px(insets.structural_bottom + 24.0);
    }
}

fn dismiss_setup_doc_modal(
    _ev: On<DismissSetupDocModal>,
    mut commands: Commands,
    overlays: Query<(Entity, &SetupDocModalOverlay)>,
    mut focus: Option<ResMut<bevy::input_focus::InputFocus>>,
) {
    for (overlay, opener) in &overlays {
        if let Some(focus) = focus.as_deref_mut() {
            focus.set(opener.0, bevy::input_focus::FocusCause::Navigated);
        }
        commands.entity(overlay).insert(Visibility::Hidden);
        commands.trigger(DeferredTask::next(move |commands| {
            commands.entity(overlay).despawn();
        }));
    }
}

// ─── sync_setup_step_ui ────────────────────────────────────

/// Rebuild the initialization form when its locale or host changes.
fn sync_setup_step_ui(
    state: Res<SetupWizardState>,
    content_hosts: Query<(Entity, Option<&Children>), With<SetupContentHost>>,
    overlay_hosts: Query<Entity, With<SetupOverlayHost>>,
    mut commands: Commands,
    mut last_key: Local<Option<SetupUiRenderKey>>,
) {
    let Ok((content_host, content_children)) = content_hosts.single() else {
        warn!("sync_setup_step_ui: SetupContentHost not found or duplicated");
        return;
    };
    let Ok(overlay_host) = overlay_hosts.single() else {
        warn!("sync_setup_step_ui: SetupOverlayHost not found or duplicated");
        return;
    };

    let content_empty = content_children.is_none_or(Children::is_empty);
    let key = SetupUiRenderKey {
        language: state.language.clone(),
        content_host,
        overlay_host,
    };
    if last_key.as_ref() == Some(&key) && !content_empty {
        return;
    }

    info!(
        content_host = ?content_host,
        overlay_host = ?overlay_host,
        content_empty,
        "sync_setup_step_ui: rebuilding"
    );
    let locale_to_rebuild = if last_key.as_ref().is_none_or(|last| last.language != key.language) {
        state.language.clone()
    } else {
        None
    };
    let expected_language = state.language.clone();
    *last_key = Some(key);

    commands.queue(move |world: &mut World| {
        let Some(lifecycle_state) = world.get_resource::<State<GuiLifecycleState>>() else {
            warn!("sync_setup_step_ui: GuiLifecycleState resource missing during queued rebuild");
            return;
        };
        if lifecycle_state.get() != &GuiLifecycleState::SetupHost {
            warn!(
                state = ?lifecycle_state.get(),
                "sync_setup_step_ui: skipped stale queued rebuild outside SetupHost"
            );
            return;
        }
        let current_content_hosts = world
            .query_filtered::<Entity, With<SetupContentHost>>()
            .iter(world)
            .collect::<Vec<_>>();
        let current_overlay_hosts = world
            .query_filtered::<Entity, With<SetupOverlayHost>>()
            .iter(world)
            .collect::<Vec<_>>();
        let content_valid = current_content_hosts.as_slice() == [content_host];
        let overlay_valid = current_overlay_hosts.as_slice() == [overlay_host];
        if !content_valid || !overlay_valid {
            warn!(
                ?content_host,
                ?overlay_host,
                ?current_content_hosts,
                ?current_overlay_hosts,
                content_valid,
                overlay_valid,
                "sync_setup_step_ui: skipped stale queued rebuild for missing setup host"
            );
            return;
        }
        if world.resource::<SetupWizardState>().language != expected_language {
            return;
        }

        if let Some(locale) = locale_to_rebuild.as_ref() {
            info!(%locale, "sync_setup_step_ui: rebuilding I18n for current language");
            world.insert_resource(crate::i18n::build_i18n(locale));
        }

        world.entity_mut(content_host).despawn_children();
        world.entity_mut(overlay_host).despawn_children();

        build_identity(world, content_host, &PageArgs::new());
    });
}

pub fn build_identity(world: &mut World, parent: Entity, _params: &PageArgs) -> Entity {
    let i18n = world.resource::<I18n>().clone();
    let svgs = world.resource::<crate::plugin::svg_icon::ResSvgIcons>().icons.clone();
    let bootstrap = world.get_resource::<BootstrapClientResource>().cloned();
    let current_name = world.resource::<SetupWizardState>().display_name.clone();
    let frame = frame::spawn(world, parent, &i18n, frame::SetupStep::Identity);
    world
        .entity_mut(frame.root)
        .insert((Name::new("setup_identity"), IdentityViewport));
    spawn_identity_language_picker(world, frame.actions, &i18n);

    let content = world
        .spawn((
            ChildOf(frame.page),
            Name::new("shell_content"),
            (
                Node {
                    min_height: Val::Px(0.0),
                    flex_shrink: 1.0,
                    flex_direction: FlexDirection::Column,
                    row_gap: Val::Px(16.0),
                    column_gap: Val::Px(20.0),
                    // The input focus ring extends 4 px beyond the control.
                    padding: UiRect::all(px(4)),
                    overflow: Overflow::scroll_y(),
                    ..default()
                },
                crate::ui::viewport::WidthLayout(|node, viewport| {
                    node.padding.right = if viewport >= crate::ui::viewport::ViewportSize::Medium {
                        Val::Px(8.0)
                    } else {
                        px(4)
                    };
                }),
            ),
            ui_widget::EnhancedScroll,
        ))
        .id();
    let fields = world
        .spawn((
            ChildOf(content),
            Name::new("setup_identity_fields"),
            Node {
                min_width: Val::ZERO,
                flex_shrink: 0.0,
                flex_direction: FlexDirection::Column,
                // Count the lower outline in the scroll extent, including at the end.
                padding: UiRect::bottom(px(4)),
                row_gap: px(6),
                ..default()
            },
        ))
        .id();
    world.spawn((
        ChildOf(fields),
        Text::new(i18n.t("setup-identity-label")),
        TextFont {
            font_size: bevy::text::FontSize::Px(14.0),
            weight: bevy::text::FontWeight::MEDIUM,
            ..default()
        },
        ui_widget::ThemedText,
        ui_widget::ThemeTextColor(ui_widget::tokens::TEXT_MUTED),
    ));

    let initial_value = if current_name.is_empty() {
        i18n.t("setup-identity-default-name")
    } else {
        current_name
    };
    let input_row = world
        .spawn((
            ChildOf(fields),
            Name::new("setup_identity_input_row"),
            Node {
                align_items: AlignItems::FlexStart,
                column_gap: px(12),
                row_gap: px(8),
                ..default()
            },
            crate::ui::viewport::WidthLayout(|node, viewport| {
                node.flex_direction = if viewport >= crate::ui::viewport::ViewportSize::Small {
                    FlexDirection::Row
                } else {
                    FlexDirection::Column
                };
            }),
        ))
        .id();
    let input_slot = world
        .spawn((
            ChildOf(input_row),
            Node {
                min_width: Val::ZERO,
                max_width: percent(100),
                ..default()
            },
            crate::ui::viewport::WidthLayout(|node, viewport| {
                let beside = viewport >= crate::ui::viewport::ViewportSize::Small;
                node.width = if beside { Val::Auto } else { percent(100) };
                node.flex_grow = if beside { 1.0 } else { 0.0 };
                node.flex_basis = if beside { Val::ZERO } else { Val::Auto };
            }),
        ))
        .id();
    world.spawn((
        ChildOf(input_slot),
        ui_widget::dialog_input(ui_widget::TextInputProps {
            placeholder: i18n.t("setup-identity-placeholder"),
            initial_value,
            ..crate::ui::widget::user_text_input::required_name()
        }),
        IdentityNameInput,
        bevy::input_focus::AutoFocus,
    ));
    let read_btn = world
        .spawn((
            ChildOf(input_row),
            ui_widget::design_system::touch_button(
                i18n.t("setup-identity-read-bt-name"),
                ui_widget::design_system::ButtonKind::Secondary,
                Some(svgs.monitor()),
            ),
            ReadBluetoothNameButton,
        ))
        .id();
    if !bluetooth_name_read_enabled(world.resource::<SetupWizardState>()) {
        world.entity_mut(read_btn).insert(InteractionDisabled);
    }
    let bootstrap_for_read = bootstrap.clone();
    world.entity_mut(read_btn).observe(
        move |_trigger: On<TapActivate>,
              mut commands: Commands,
              mut wizard: ResMut<SetupWizardState>,
              inputs: Query<(Entity, &TextInputValue), With<IdentityNameInput>>| {
            info!("Read system Bluetooth name requested");
            if !bluetooth_name_read_enabled(&wizard) {
                warn!("A device-name permission request is already in flight");
                return;
            }
            let Ok((owner, value)) = inputs.single() else { return };
            wizard.pending_identity_name = Some((owner, value.0.clone()));
            let generation = wizard.android_permissions.activity_generation;
            apply_permission_intent_locally(&mut wizard, SetupPermissionKind::DeviceNameSuggestion, true);
            let bootstrap = bootstrap_for_read.as_ref().map(|resource| resource.0.clone());
            match request_system_bluetooth_name(generation) {
                Ok(Some(name)) => {
                    commands.queue(move |world: &mut World| {
                        apply_identity_name_suggestion(world, name);
                    });
                }
                Ok(None) => {
                    wizard.android_permissions.pending = Some(AndroidSetupPermissionRequest::DeviceNameSuggestion);
                    let Some(bootstrap) = bootstrap else {
                        wizard.pending_identity_name = None;
                        warn!("Bluetooth name read requested without bootstrap client");
                        mark_permission_request_failed_locally(
                            &mut wizard,
                            SetupPermissionKind::DeviceNameSuggestion,
                            SetupPermissionError::BootstrapRequestFailed,
                        );
                        return;
                    };
                    commands.trigger(AsyncTask::spawn(move |_ivk| async move {
                        let mut cq = bevy::ecs::world::CommandQueue::default();
                        let result: anyhow::Result<()> = async {
                            bootstrap
                                .save_permission_intent(
                                    SetupPermissionKind::DeviceNameSuggestion,
                                    SetupPermissionIntent::Allow,
                                )
                                .await?;
                            let request = bootstrap
                                .begin_platform_permission_request(
                                    SetupPermissionKind::DeviceNameSuggestion,
                                    generation,
                                )
                                .await?;
                            #[cfg(target_os = "android")]
                            {
                                request_android_setup_permission(
                                    &request.android_request_id,
                                    request.activity_generation,
                                )
                                .map_err(anyhow::Error::msg)?;
                            }
                            #[cfg(not(target_os = "android"))]
                            {
                                bootstrap
                                    .submit_platform_permission_result(
                                        SetupPermissionKind::DeviceNameSuggestion,
                                        request.setup_session_id.clone(),
                                        request.request_generation,
                                        SetupPlatformPermissionStatus::NotRequired,
                                    )
                                    .await?;
                                cq.push(move |world: &mut World| {
                                    let mut state = world.resource_mut::<SetupWizardState>();
                                    let record = state
                                        .permission_records
                                        .entry(SetupPermissionKind::DeviceNameSuggestion)
                                        .or_insert_with(|| {
                                            SetupPermissionState::new(
                                                SetupPermissionKind::DeviceNameSuggestion,
                                                request.setup_session_id,
                                            )
                                        });
                                    record.platform_status = SetupPlatformPermissionStatus::NotRequired;
                                    record.effective_status = SetupPermissionEffectiveStatus::Satisfied;
                                    record.pending_android_request_id = None;
                                    state.android_permissions.pending = None;
                                });
                            }
                            Ok(())
                        }
                        .await;
                        if let Err(error) = result {
                            warn!(error = %error, "Failed to request Bluetooth name permission");
                            cq.push(move |world: &mut World| {
                                world.resource_mut::<SetupWizardState>().pending_identity_name = None;
                                mark_permission_request_failed_locally(
                                    &mut world.resource_mut::<SetupWizardState>(),
                                    SetupPermissionKind::DeviceNameSuggestion,
                                    SetupPermissionError::BootstrapRequestFailed,
                                );
                            });
                        }
                        Ok(cq)
                    }));
                }
                Err(err) => {
                    wizard.pending_identity_name = None;
                    warn!(%err, "Failed to request system Bluetooth name");
                }
            }
        },
    );

    if begin_automatic_identity_name(&mut world.resource_mut::<SetupWizardState>()) {
        world.commands().trigger(TapActivate { entity: read_btn });
    }

    let footer = world
        .spawn((
            ChildOf(frame.page),
            Name::new("shell_footer"),
            frame::footer(JustifyContent::SpaceBetween),
        ))
        .id();
    spawn_setup_terms(world, footer, &i18n);
    let button = world
        .spawn((
            ChildOf(footer),
            (
                ui_widget::design_system::touch_button(
                    i18n.t("setup-finish"),
                    ui_widget::design_system::ButtonKind::Primary,
                    None,
                ),
                crate::ui::viewport::WidthLayout(|node, viewport| {
                    node.width = if viewport >= crate::ui::viewport::ViewportSize::Small {
                        Val::Auto
                    } else {
                        percent(100)
                    };
                }),
                SaveContinueMarker,
            ),
        ))
        .with_child(ui_widget::design_system::button_icon(svgs.chevron_right()))
        .id();
    world.entity_mut(button).observe(submit_initial_setup);

    frame.root
}

fn spawn_setup_terms(world: &mut World, footer: Entity, i18n: &I18n) {
    use ui_widget::design_system as ds;

    let link = |key: &str| {
        let (button, hover, index, mut classes) = ds::button_root(ds::ButtonKind::Ghost);
        classes.add("ordinary-setup-document-link");
        (
            button,
            hover,
            index,
            classes,
            children![(ds::button_label(i18n.t(key)), bevy::text::Underline)],
        )
    };
    let links = world
        .spawn((
            ChildOf(footer),
            Name::new("setup_document_links"),
            Node {
                min_width: Val::ZERO,
                flex_wrap: FlexWrap::Wrap,
                column_gap: px(2),
                ..default()
            },
        ))
        .id();
    world.spawn((ChildOf(links), link("setup-license-read"), observe(on_open_setup_terms)));
    world.spawn((
        ChildOf(links),
        link("setup-docs-privacy"),
        observe(on_open_setup_privacy),
    ));
}

fn on_open_setup_privacy(
    event: On<TapActivate>,
    mut commands: Commands,
    overlay_hosts: Query<Entity, With<SetupOverlayHost>>,
    insets: Res<SafeAreaInsets>,
) {
    open_setup_document(&mut commands, &overlay_hosts, *insets, event.entity, false);
}

fn spawn_identity_language_picker(world: &mut World, parent: Entity, i18n: &I18n) {
    let icons = &world.resource::<crate::plugin::svg_icon::ResSvgIcons>().icons;
    let props = ui_widget::SelectProps {
        options: crate::i18n::LOCALES
            .iter()
            .map(|entry| ui_widget::SelectOption::new(entry.code, entry.display_name))
            .collect(),
        selected: Some(i18n.locale()),
        chevron: Some(icons.chevron_down().0),
        ..default()
    };
    let icon = world
        .spawn((
            icons.languages(),
            Node {
                width: px(16),
                height: px(16),
                margin: UiRect::right(px(8)),
                flex_shrink: 0.0,
                ..default()
            },
            ui_widget::ThemeTextColor(ui_widget::tokens::TEXT_MUTED),
            Pickable::IGNORE,
        ))
        .id();
    world
        .spawn((
            ChildOf(parent),
            ui_widget::select(props, ()),
            observe(
                |change: On<ui_widget::SelectChanged>,
                 mut state: ResMut<SetupWizardState>,
                 inputs: Query<&TextInputValue, With<IdentityNameInput>>| {
                    if let Ok(input) = inputs.single() {
                        state.display_name = input.0.clone();
                    }
                    state.language = Some(change.value.clone());
                },
            ),
        ))
        .insert_children(0, &[icon]);
}

fn submit_initial_setup(
    _: On<TapActivate>,
    mut commands: Commands,
    mut setup: ResMut<SetupPhaseResource>,
    mut gate: ResMut<SetupSubmissionGate>,
    state: Res<SetupWizardState>,
    bootstrap: Option<Res<BootstrapClientResource>>,
    inputs: Query<&TextInputValue, With<IdentityNameInput>>,
    i18n: Res<I18n>,
) {
    let (Some(bootstrap), Ok(input)) = (bootstrap, inputs.single()) else {
        return;
    };
    let name = match lianyin_share::user_text::normalize_required_name(&input.0) {
        Ok(name) => name,
        Err(_) => {
            crate::ui::widget::user_text_input::show_invalid_warning(&mut commands, &i18n);
            return;
        }
    };
    let Some(generation) = reserve_setup_submission(&mut gate, &mut setup) else {
        return;
    };
    let accepted = lianyin_share::license::LICENSE_VERSION.to_string();
    commands.insert_resource(crate::ui::view::post_activation_guide::PostActivationGuideRequested {
        activation_generation: generation,
    });
    actions::submit_initial_setup_action(bootstrap.0.clone(), name, state.language.clone(), generation, accepted)(
        &mut commands,
    );
}

// ─── Doc Modal ──────────────────────────────────────────────

fn build_doc_modal(
    world: &mut World,
    overlay_host: Entity,
    insets: SafeAreaInsets,
    i18n: &I18n,
    opener: Entity,
    terms: bool,
) {
    let svgs = world.resource::<crate::plugin::svg_icon::ResSvgIcons>().icons.clone();
    let title = i18n.t(if terms {
        "setup-license-read"
    } else {
        "setup-docs-privacy"
    });
    let summary = i18n.t("setup-docs-privacy-summary");

    let overlay = world
        .spawn((
            ChildOf(overlay_host),
            Name::new("doc_modal_overlay"),
            SetupDocModalOverlay(opener),
            crate::ui::layout::OrdinarySkinScope,
            Button,
            Pickable::default(),
            Node {
                position_type: PositionType::Absolute,
                left: Val::Px(0.0),
                right: Val::Px(0.0),
                top: Val::Px(0.0),
                bottom: Val::Px(0.0),
                width: Val::Percent(100.0),
                height: Val::Percent(100.0),
                ..default()
            },
            ui_widget::ThemeBackgroundColor(ui_widget::tokens::DIALOG_OVERLAY),
        ))
        .id();
    world
        .entity_mut(overlay)
        .observe(move |trigger: On<Activate>, mut commands: Commands| {
            if trigger.entity == overlay {
                commands.trigger(DismissSetupDocModal);
            }
        });

    let safe_frame = world.spawn((ChildOf(overlay), setup_overlay_safe_frame(insets))).id();

    let card = world
        .spawn((
            ChildOf(safe_frame),
            Name::new("doc_modal_card"),
            ui_widget::DialogContainer,
            ui_widget::design_system::modal_surface(title.clone()),
            bevy::input_focus::tab_navigation::TabGroup::modal(),
            Node {
                display: Display::Flex,
                flex_direction: FlexDirection::Column,
                width: Val::Percent(100.0),
                max_width: Val::Px(840.0),
                max_height: Val::Percent(100.0),
                min_height: Val::Px(0.0),
                overflow: Overflow::clip(),
                border: UiRect::all(Val::Px(1.0)),
                border_radius: bevy::ui::BorderRadius::all(Val::Px(14.0)),
                ..default()
            },
            ui_widget::ThemeBackgroundColor(ui_widget::tokens::DIALOG_BG),
            ui_widget::ThemeBorderColor(ui_widget::tokens::DIALOG_BORDER),
        ))
        .id();

    // Header
    let header = world
        .spawn((
            ChildOf(card),
            Node {
                align_items: AlignItems::FlexStart,
                justify_content: JustifyContent::SpaceBetween,
                row_gap: Val::Px(16.0),
                column_gap: Val::Px(16.0),
                padding: UiRect::all(Val::Px(24.0)),
                border: UiRect::bottom(Val::Px(1.0)),
                flex_shrink: 0.0,
                ..default()
            },
            ui_widget::ThemeBorderColor(ui_widget::tokens::BORDER),
        ))
        .id();

    let header_texts = world
        .spawn((
            ChildOf(header),
            Node {
                flex_direction: FlexDirection::Column,
                row_gap: Val::Px(4.0),
                column_gap: Val::Px(4.0),
                min_width: Val::Px(0.0),
                flex_grow: 1.0,
                flex_shrink: 1.0,
                flex_basis: Val::Percent(0.0),
                ..default()
            },
        ))
        .id();
    world.spawn((
        ChildOf(header_texts),
        Text::new(title),
        (
            TextFont {
                font_size: bevy::text::FontSize::Px(24.0),
                weight: bevy::text::FontWeight::MEDIUM,
                ..default()
            },
            bevy::text::LineHeight::RelativeToFont(1.25),
        ),
        ui_widget::ThemedText,
        ui_widget::ThemeTextColor(ui_widget::tokens::TEXT_PRIMARY),
    ));

    let close_btn = world
        .spawn((
            ChildOf(header),
            Name::new("setup-document-close"),
            ui_widget::design_system::icon_button_root(i18n.t("close"), ui_widget::design_system::ButtonKind::Ghost),
            Node {
                flex_shrink: 0.0,
                ..default()
            },
            children![ui_widget::design_system::button_icon(svgs.x())],
        ))
        .id();
    if let Some(mut focus) = world.get_resource_mut::<bevy::input_focus::InputFocus>() {
        focus.set(close_btn, bevy::input_focus::FocusCause::Navigated);
    }
    world
        .entity_mut(close_btn)
        .observe(move |_trigger: On<TapActivate>, mut commands: Commands| {
            commands.trigger(DismissSetupDocModal);
        });

    let body = world
        .spawn((
            ChildOf(card),
            Name::new("doc_modal_body"),
            ui_widget::EnhancedScroll,
            Node {
                display: Display::Flex,
                flex_direction: FlexDirection::Column,
                flex_grow: 1.0,
                min_height: Val::Px(0.0),
                overflow: Overflow::scroll_y(),
                padding: UiRect::all(Val::Px(24.0)),
                row_gap: Val::Px(16.0),
                ..default()
            },
        ))
        .id();

    if terms {
        let language = world.resource::<SetupWizardState>().language.as_deref().unwrap_or("en");
        let text = lianyin_share::license::terms(language);
        for paragraph in text.split("\n\n") {
            world.spawn((
                ChildOf(body),
                Text::new(paragraph),
                (
                    Node {
                        flex_shrink: 0.0,
                        ..default()
                    },
                    TextFont {
                        font_size: bevy::text::FontSize::Px(14.0),
                        ..default()
                    },
                    bevy::text::LineHeight::RelativeToFont(1.625),
                ),
                ui_widget::ThemedText,
                ui_widget::ThemeTextColor(ui_widget::tokens::TEXT_PRIMARY),
            ));
        }
        return;
    }

    // Summary
    world.spawn((
        ChildOf(body),
        Text::new(summary),
        (
            TextFont {
                font_size: bevy::text::FontSize::Px(14.0),
                ..default()
            },
            bevy::text::LineHeight::RelativeToFont(1.625),
        ),
        ui_widget::ThemedText,
        ui_widget::ThemeTextColor(ui_widget::tokens::TEXT_SECONDARY),
    ));

    // Sections
    let sections: Vec<(&str, Vec<&str>)> = vec![
        ("setup-docs-privacy-s1-heading", vec!["setup-docs-privacy-s1-p1"]),
        (
            "setup-docs-privacy-s2-heading",
            vec!["setup-docs-privacy-s2-p1", "setup-docs-privacy-s2-p2"],
        ),
    ];

    for (heading_key, paragraph_keys) in &sections {
        world.spawn((
            ChildOf(body),
            Text::new(i18n.t(heading_key)),
            (
                Node {
                    margin: UiRect::top(Val::Px(8.0)),
                    ..default()
                },
                TextFont {
                    font_size: bevy::text::FontSize::Px(16.0),
                    weight: bevy::text::FontWeight::BOLD,
                    ..default()
                },
            ),
            ui_widget::ThemedText,
            ui_widget::ThemeTextColor(ui_widget::tokens::TEXT_PRIMARY),
        ));
        for p_key in paragraph_keys {
            world.spawn((
                ChildOf(body),
                Text::new(i18n.t(p_key)),
                (
                    TextFont {
                        font_size: bevy::text::FontSize::Px(14.0),
                        ..default()
                    },
                    bevy::text::LineHeight::RelativeToFont(1.625),
                ),
                ui_widget::ThemedText,
                ui_widget::ThemeTextColor(ui_widget::tokens::TEXT_SECONDARY),
            ));
        }
    }

    let open_label = i18n.t("setup-docs-privacy-open");
    world.spawn((
        ChildOf(body),
        (
            ui_widget::design_system::labelled_button(
                (open_label).into(),
                ui_widget::design_system::ButtonKind::Secondary,
                Some(svgs.link()),
            ),
            observe(move |_trigger: On<TapActivate>, mut commands: Commands| {
                if let Err(error) = open_privacy_policy() {
                    warn!(%error, "Failed to open the public privacy notice");
                    commands.trigger(WarningEvent {
                        i18n_key: "setup-privacy-policy-open-failed".into(),
                        args: Default::default(),
                    });
                }
            }),
        ),
    ));
}

fn on_open_setup_terms(
    event: On<TapActivate>,
    mut commands: Commands,
    overlay_hosts: Query<Entity, With<SetupOverlayHost>>,
    insets: Res<SafeAreaInsets>,
) {
    open_setup_document(&mut commands, &overlay_hosts, *insets, event.entity, true);
}

fn open_setup_document(
    commands: &mut Commands,
    overlay_hosts: &Query<Entity, With<SetupOverlayHost>>,
    insets: SafeAreaInsets,
    opener: Entity,
    terms: bool,
) {
    let Ok(host) = overlay_hosts.single() else {
        return;
    };
    commands.queue(move |world: &mut World| {
        if world.get::<SetupOverlayHost>(host).is_none()
            || world
                .get_resource::<State<GuiLifecycleState>>()
                .is_none_or(|state| *state.get() != GuiLifecycleState::SetupHost)
        {
            return;
        }
        let i18n = world.resource::<I18n>().clone();
        world.entity_mut(host).despawn_children();
        build_doc_modal(world, host, insets, &i18n, opener, terms);
    });
}

fn reserve_setup_submission(gate: &mut SetupSubmissionGate, setup: &mut SetupPhaseResource) -> Option<u64> {
    if !matches!(setup.phase, SetupPhase::Ready) || gate.in_flight {
        return None;
    }
    gate.in_flight = true;
    setup.generation = setup.generation.wrapping_add(1);
    Some(setup.generation)
}

fn clear_setup_submission_gate(world: &mut World) {
    if let Some(mut gate) = world.get_resource_mut::<SetupSubmissionGate>() {
        gate.in_flight = false;
    }
}

#[cfg(test)]
mod tests {
    include!("setup/tests.rs");
}
