//! 设备页的网络偏好。只读取已展示设置及其运行状态。

use crate::{
    lifecycle::NetworkStatusResource,
    plugin::{
        AsyncTask,
        svg_icon::{ResSvgIcons, SvgIconsArc},
    },
    ui::widget::setting_row::{
        apply_select_snapshot, apply_switch_snapshot, mount_settings_row, mount_settings_row_with_copy,
        save_select_on_change, save_switch_on_change, settings_row_copy, settings_row_description, settings_row_title,
        settings_row_with_copy,
    },
};
use bevy::{
    ecs::{relationship::RelatedSpawner, spawn::SpawnWith, world::CommandQueue},
    prelude::*,
    ui::InteractionDisabled,
    ui_widgets::{Activate, observe},
};
use fluent_bundle::FluentArgs;
use lianyin_share::structs::{invoke::SetNetworkPreferencesInvoke, settings::ListenPort};
use lianyin_share::structs::{
    invoke::{InvokeSenderTrait, IrohRelayStatus, SetAssistedActivationReceivingInvoke, SetEnhancedScanInvoke},
    lifecycle::NetworkStatus,
    settings::{BackendSettings, CongestionControl, NetworkStartupPreferences},
};
use ui_widget::design_system::{ButtonKind, labelled_button};
use ui_widget::{SelectOption, SelectProps, TapActivate};
use ui_widget::{ThemeBackgroundColor, ThemeTextColor, tokens};

use super::OpenListenPortDialog;
use crate::ui::popup::PopupLayer;
use crate::ui::view::port_input::{ListenPortValidationError, parse_listen_port_input};
use crate::ui::view::settings::{desktop_only_setting_visible, preference_card};

#[derive(Component)]
struct ListenPortText;

#[derive(Component)]
struct ListenPortDescription;

fn refresh_port_display(world: &mut World) {
    let status = world.get_resource::<NetworkStatusResource>().map(|r| r.status.clone());
    render_port(world, status.as_ref());
}

fn port_display(
    i18n: &crate::i18n::I18n,
    fixed: Option<u16>,
    status: Option<&NetworkStatus>,
) -> (String, String, bool) {
    let running = match status {
        Some(NetworkStatus::Running { port }) => Some(*port),
        _ => None,
    };
    let value = fixed
        .map(|port| port.to_string())
        .unwrap_or_else(|| i18n.t("settings-network-listen-port-auto"));
    let description = match running {
        Some(port) if fixed != Some(port) => {
            let mut args = FluentArgs::new();
            args.set("port", port.to_string());
            i18n.t_args(
                if fixed.is_some() {
                    "settings-network-listen-port-pending"
                } else {
                    "settings-network-listen-port-running"
                },
                &args,
            )
        }
        _ => i18n.t("settings-network-listen-port-edit-note"),
    };
    let show_firewall = !cfg!(target_os = "linux") || (fixed.is_some() && fixed == running);
    (value, description, show_firewall)
}

pub(super) fn render_port(world: &mut World, status: Option<&NetworkStatus>) {
    let Some(card) = world.query::<&NetworkPreferenceControls>().iter(world).next().copied() else {
        return;
    };
    let (value, description, show_firewall) =
        port_display(world.resource::<crate::i18n::I18n>(), card.listen_port, status);
    for mut text in world
        .query_filtered::<&mut Text, With<ListenPortText>>()
        .iter_mut(world)
    {
        text.set_if_neq(Text::new(value.clone()));
    }
    for mut text in world
        .query_filtered::<&mut Text, With<ListenPortDescription>>()
        .iter_mut(world)
    {
        text.set_if_neq(Text::new(description.clone()));
    }
    if let Some(row) = card.firewall {
        ui_widget::focus::set_flex(world, row, show_firewall, card.ip_history_probe);
    }
}

#[derive(Component)]
struct FirewallRow;

#[derive(Component)]
struct FirewallFeedback;

const CONGESTION_OPTIONS: [CongestionControl; 2] = [CongestionControl::Cubic, CongestionControl::Bbr3];

fn congestion_label(algorithm: CongestionControl) -> &'static str {
    match algorithm {
        CongestionControl::Cubic => "CUBIC",
        CongestionControl::Bbr3 => "BBRv3",
    }
}

#[derive(Event)]
pub(crate) struct IrohRelayStatusChanged(pub IrohRelayStatus);

#[derive(Component, Default)]
struct IrohRelayStatusText {
    received_update: bool,
}

fn enhanced_connection_description(i18n: &crate::i18n::I18n, status: IrohRelayStatus) -> String {
    let key = match status {
        IrohRelayStatus::Disabled => "settings-network-relay-status-disabled",
        IrohRelayStatus::Connecting => "settings-network-relay-status-connecting",
        IrohRelayStatus::Connected => "settings-network-relay-status-connected",
        IrohRelayStatus::Unavailable => "settings-network-relay-status-unavailable",
    };
    let mut args = FluentArgs::new();
    args.set("status", i18n.t(key));
    i18n.t_args("settings-network-enhanced-connection-desc-with-status", &args)
}

pub(in crate::ui::view::settings) fn install_iroh_relay_status(app: &mut App) {
    app.add_observer(load_iroh_relay_status)
        .add_observer(on_iroh_relay_status_changed);
}

fn load_iroh_relay_status(event: On<Add<IrohRelayStatusText>>, mut commands: Commands) {
    let entity = event.event_target();
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let status = ivk.get_iroh_relay_status().await?;
        let mut queue = CommandQueue::default();
        queue.push(move |world: &mut World| {
            if !world
                .get::<IrohRelayStatusText>(entity)
                .is_some_and(|label| !label.received_update)
            {
                return;
            }
            let text = enhanced_connection_description(world.resource::<crate::i18n::I18n>(), status);
            if let Some(mut label) = world.get_mut::<Text>(entity) {
                label.set_if_neq(Text::new(text));
            }
        });
        Ok(queue)
    }));
}

fn on_iroh_relay_status_changed(
    event: On<IrohRelayStatusChanged>,
    mut labels: Query<(&mut IrohRelayStatusText, &mut Text)>,
    i18n: Res<crate::i18n::I18n>,
) {
    for (mut state, mut label) in &mut labels {
        state.received_update = true;
        label.set_if_neq(Text::new(enhanced_connection_description(&i18n, event.0)));
    }
}

/// 只捕获设备页用到的设置。行挂载后，已确认值由对应控件持有。
pub(super) struct NetworkPreferencesView {
    startup: NetworkStartupPreferences,
    enhanced_scan: bool,
    receiving: bool,
    ip_history_probe: bool,
}

impl NetworkPreferencesView {
    pub(super) fn new(settings: &BackendSettings) -> Self {
        Self {
            startup: settings.into(),
            enhanced_scan: settings.enhanced_scan_enabled,
            receiving: settings.assisted_activation_receiving_enabled,
            ip_history_probe: settings.ip_history_probe_enabled,
        }
    }
}

#[derive(Component, Clone, Copy)]
pub(super) struct NetworkPreferenceControls {
    listen_port: Option<u16>,
    congestion: Entity,
    receiving: Entity,
    nat: Entity,
    ip_history_probe: Entity,
    enhanced_scan: Option<Entity>,
    firewall: Option<Entity>,
}

pub(super) fn refresh_network_preferences(world: &mut World, card: Entity, view: NetworkPreferencesView) {
    let Some(mut controls) = world.get_mut::<NetworkPreferenceControls>(card) else {
        return;
    };
    let port_changed = controls.listen_port != view.startup.fixed_listen_port;
    if port_changed {
        controls.listen_port = view.startup.fixed_listen_port;
    }
    let controls = *controls;
    if port_changed {
        refresh_port_display(world);
    }
    apply_select_snapshot(world, controls.congestion, congestion_label(view.startup.congestion));
    apply_switch_snapshot(world, controls.receiving, view.receiving);
    apply_switch_snapshot(world, controls.nat, view.startup.nat);
    apply_switch_snapshot(world, controls.ip_history_probe, view.ip_history_probe);
    if let Some(scan) = controls.enhanced_scan {
        apply_switch_snapshot(world, scan, view.enhanced_scan);
    }
}

fn mount_switch(
    rows: &mut ChildSpawner,
    label: String,
    description: impl Bundle,
    enabled: bool,
    save: impl Bundle,
) -> Entity {
    let parent = rows.target_entity();
    let control = mount_settings_row_with_copy(
        rows.world_mut(),
        parent,
        settings_row_copy(settings_row_title(label.clone()), description),
        ui_widget::design_system::switch_control(label, save),
    );
    ui_widget::design_system::set_checked(rows.world_mut(), control, enabled);
    control
}

fn mount_nat(rows: &mut ChildSpawner, i18n: &crate::i18n::I18n, enabled: bool) -> Entity {
    mount_switch(
        rows,
        i18n.t("settings-network-enhanced-connection"),
        (
            settings_row_description(i18n.t("settings-network-enhanced-connection-desc")),
            IrohRelayStatusText::default(),
        ),
        enabled,
        save_switch_on_change(
            "settings-network-enhanced-connection-save-failed",
            |ivk, enabled| async move {
                ivk.set_network_preferences(SetNetworkPreferencesInvoke {
                    nat: Some(enabled),
                    ..default()
                })
                .await
                .map(|status| status.saved.nat)
            },
        ),
    )
}

pub(super) fn network_settings_card(
    view: NetworkPreferencesView,
    icons: SvgIconsArc,
    i18n: crate::i18n::I18n,
) -> impl Bundle {
    let desktop_visible = desktop_only_setting_visible(cfg!(any(target_os = "android", target_os = "ios")));
    let listen_port = view.startup.fixed_listen_port;
    let listen_port_label = i18n.t("settings-network-listen-port");
    let edit_port_label = i18n.t("settings-network-listen-port-edit");
    let firewall_label = i18n.t("settings-network-firewall");
    let firewall_desc = i18n.t("settings-network-firewall-desc");
    let fix_firewall_label = i18n.t("button-fix-firewall");

    (
        Name::new("network_settings_card"),
        preference_card(),
        bevy_flair::prelude::ClassList::new("ly-preference-group ly-network-preferences"),
        Children::spawn(SpawnWith(move |s: &mut RelatedSpawner<ChildOf>| {
            let card = s.target_entity();
            let (listen_port_value, listen_port_desc, show_firewall) = port_display(
                &i18n,
                listen_port,
                s.world()
                    .get_resource::<NetworkStatusResource>()
                    .map(|state| &state.status),
            );
            // ── 监听端口 ──
            s.spawn(settings_row_with_copy(
                settings_row_copy(
                    settings_row_title(listen_port_label),
                    (settings_row_description(listen_port_desc), ListenPortDescription),
                ),
                (
                    Node {
                        align_items: AlignItems::Center,
                        column_gap: Val::Px(8.0),
                        ..default()
                    },
                    children![
                        (
                            ListenPortText,
                            Text::new(listen_port_value),
                            Node {
                                padding: UiRect::axes(Val::Px(6.0), Val::Px(2.0)),
                                border_radius: BorderRadius::MAX,
                                flex_shrink: 0.0,
                                ..default()
                            },
                            ui_widget::ui_text_font(12.0),
                            ThemeBackgroundColor(tokens::SURFACE_SOFT),
                            ThemeTextColor(tokens::TEXT_SECONDARY),
                        ),
                        (
                            labelled_button(edit_port_label, ButtonKind::Secondary, None),
                            Name::new("edit_listen_port"),
                            observe(
                                move |_: On<TapActivate>,
                                      cards: Query<&NetworkPreferenceControls>,
                                      mut commands: Commands| {
                                    if let Ok(card) = cards.get(card) {
                                        commands.trigger(OpenListenPortDialog {
                                            current_port: card.listen_port,
                                        });
                                    }
                                }
                            ),
                        ),
                    ],
                ),
                false,
            ));
            let congestion = mount_settings_row(
                s.world_mut(),
                card,
                i18n.t("settings-network-congestion"),
                i18n.t("settings-network-congestion-desc"),
                ui_widget::select(
                    SelectProps {
                        options: CONGESTION_OPTIONS
                            .into_iter()
                            .map(congestion_label)
                            .map(|label| SelectOption::new(label, label))
                            .collect(),
                        selected: Some(congestion_label(view.startup.congestion).into()),
                        chevron: Some(icons.chevron_down().0),
                        ..default()
                    },
                    save_select_on_change(
                        "settings-network-congestion-save-failed",
                        |key| {
                            CONGESTION_OPTIONS
                                .into_iter()
                                .find(|&algorithm| congestion_label(algorithm) == key)
                        },
                        |ivk, algorithm| async move {
                            ivk.set_network_preferences(SetNetworkPreferencesInvoke {
                                congestion: Some(algorithm),
                                ..default()
                            })
                            .await
                            .map(|status| congestion_label(status.saved.congestion))
                        },
                    ),
                ),
            );
            let receiving = mount_switch(
                s,
                i18n.t("settings-assisted-receiving"),
                settings_row_description(i18n.t("settings-assisted-receiving-desc")),
                view.receiving,
                save_switch_on_change("settings-assisted-receiving-save-failed", |ivk, enabled| async move {
                    ivk.set_assisted_activation_receiving(SetAssistedActivationReceivingInvoke { enabled })
                        .await
                        .map(|reply| reply.enabled)
                }),
            );
            let nat = mount_nat(s, &i18n, view.startup.nat);
            let ip_history_probe = mount_switch(
                s,
                i18n.t("settings-network-ip-history-probe"),
                settings_row_description(i18n.t("settings-network-ip-history-probe-desc")),
                view.ip_history_probe,
                save_switch_on_change(
                    "settings-network-ip-history-probe-save-failed",
                    |ivk, enabled| async move {
                        ivk.set_network_preferences(SetNetworkPreferencesInvoke {
                            ip_history_probe: Some(enabled),
                            ..default()
                        })
                        .await
                        .map(|status| status.ip_history_probe)
                    },
                ),
            );
            let enhanced_scan = cfg!(target_os = "android").then(|| {
                mount_switch(
                    s,
                    i18n.t("settings-network-enhanced-scan"),
                    settings_row_description(i18n.t("settings-network-enhanced-scan-desc")),
                    view.enhanced_scan,
                    save_switch_on_change("settings-general-display-save-failed", |ivk, enabled| async move {
                        ivk.set_enhanced_scan(SetEnhancedScanInvoke { enabled })
                            .await
                            .map(|reply| reply.enabled)
                    }),
                )
            });

            // ── 修复防火墙 ──
            let firewall = desktop_visible.then(|| {
                s.spawn((
                    FirewallRow,
                    settings_row_with_copy(
                        settings_row_copy(
                            settings_row_title(firewall_label),
                            (settings_row_description(firewall_desc), FirewallFeedback),
                        ),
                        (
                            labelled_button(fix_firewall_label, ButtonKind::Secondary, Some(icons.shield_check())),
                            observe(on_fix_firewall),
                        ),
                        true,
                    ),
                ))
                .id()
            });
            if let Some(row) = firewall {
                ui_widget::focus::set_flex(s.world_mut(), row, show_firewall, ip_history_probe);
            }
            let world = s.world_mut();
            world.entity_mut(card).insert(NetworkPreferenceControls {
                listen_port,
                congestion,
                receiving,
                nat,
                ip_history_probe,
                enhanced_scan,
                firewall,
            });
        })),
    )
}

fn on_fix_firewall(
    event: On<Activate>,
    parents: Query<&ChildOf>,
    children: Query<&Children>,
    rows: Query<(), With<FirewallRow>>,
    buttons: Query<Has<InteractionDisabled>>,
    mut feedback: Query<&mut Text, With<FirewallFeedback>>,
    i18n: Res<crate::i18n::I18n>,
    mut commands: Commands,
) {
    let button = event.entity;
    if buttons.get(button) != Ok(false) {
        return;
    }
    let Some(row) = parents.iter_ancestors(button).find(|entity| rows.contains(*entity)) else {
        return;
    };
    let Some(status) = children.iter_descendants(row).find(|entity| feedback.contains(*entity)) else {
        return;
    };
    if let Ok(mut text) = feedback.get_mut(status) {
        *text = Text::new(i18n.t("settings-network-firewall-working"));
    }
    commands.entity(status).insert(ThemeTextColor(tokens::TEXT_MUTED));
    commands.entity(button).insert(InteractionDisabled);
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let result = ivk.fix_firewall().await;
        let key = match result {
            Ok(result) => {
                tracing::info!(status = %result.status, message = %result.message, "fix_firewall result");
                match result.status.as_str() {
                    "added" => "settings-network-firewall-added",
                    "already_exists" => "settings-network-firewall-exists",
                    "not_needed" => "settings-network-firewall-not-needed",
                    _ => "settings-network-firewall-failed",
                }
            }
            Err(error) => {
                tracing::warn!(%error, "Unable to fix firewall");
                "settings-network-firewall-failed"
            }
        };
        let mut queue = CommandQueue::default();
        queue.push(move |world: &mut World| {
            let Ok(mut control) = world.get_entity_mut(button) else {
                return;
            };
            control.remove::<InteractionDisabled>();
            let message = world.resource::<crate::i18n::I18n>().t(key);
            if let Some(mut text) = world.get_mut::<Text>(status) {
                *text = Text::new(message);
                if key == "settings-network-firewall-failed" {
                    world.entity_mut(status).insert(ThemeTextColor(tokens::ORDINARY_DANGER));
                }
            }
        });
        Ok(queue)
    }));
}

pub(crate) fn on_open_listen_port_dialog(
    ev: On<OpenListenPortDialog>,
    mut commands: Commands,
    icons: Res<ResSvgIcons>,
    i18n: Res<crate::i18n::I18n>,
    popup_layers: Query<Entity, With<PopupLayer>>,
) {
    let Ok(popup_layer) = popup_layers.single() else {
        warn!("PopupLayer not found");
        return;
    };

    let current_port = ev.current_port;
    let title = i18n.t("settings-network-listen-port-edit-title");
    let field_label = i18n.t("startup-error-port-edit-port-label");
    let placeholder = i18n.t("startup-error-port-edit-port-placeholder");
    let note = i18n.t("settings-network-listen-port-edit-note");
    let cancel_label = i18n.t("cancel");
    let save_label = i18n.t("save");

    ui_widget::spawn_form_dialog(
        &mut commands,
        popup_layer,
        title.as_str(),
        note,
        420.0,
        (i18n.t("close"), icons.icons.x()),
        SpawnWith(move |body: &mut ChildSpawner| {
            body.spawn(ui_widget::dialog_field(
                field_label.as_str(),
                (
                    bevy::input_focus::AutoFocus,
                    ui_widget::dialog_input(ui_widget::TextInputProps {
                        placeholder,
                        initial_value: current_port.map(|port| port.to_string()).unwrap_or_default(),
                        ..crate::ui::widget::user_text_input::port()
                    }),
                ),
            ));
        }),
        SpawnWith(move |footer: &mut ChildSpawner| {
            use ui_widget::design_system::{ButtonKind, labelled_button};
            footer.spawn((
                labelled_button(cancel_label, ButtonKind::Ghost, None),
                observe(|ev: On<Activate>, mut commands: Commands| {
                    commands.trigger(ui_widget::RequestDialogClose { entity: ev.entity });
                }),
            ));
            footer.spawn((
                labelled_button(save_label, ButtonKind::Primary, None),
                observe(submit_listen_port),
            ));
        }),
    );
}

fn submit_listen_port(
    ev: On<Activate>,
    mut commands: Commands,
    form: ui_widget::DialogForm,
    i18n: Res<crate::i18n::I18n>,
) {
    let button = ev.entity;
    let Some((editor, input)) = form.text_input(button) else {
        error!("Listen port dialog save ignored because input entity is missing");
        return;
    };
    let port = match parse_listen_port_input(input) {
        Ok(port) => port,
        Err(error) => {
            commands.queue(ui_widget::reject_input(
                editor,
                i18n.t(listen_port_validation_key(error)),
            ));
            return;
        }
    };
    commands.queue(move |world: &mut World| ui_widget::set_field_error(world, editor, None));
    commands.entity(button).insert(InteractionDisabled);
    let save_failed = i18n.t("settings-general-display-save-failed");
    commands.trigger(save_listen_port(port, button, editor, save_failed));
}

fn save_listen_port(port: Option<u16>, button: Entity, editor: Entity, save_failed: String) -> AsyncTask {
    AsyncTask::spawn(async move |ivk| {
        let result = async {
            let port = match port {
                None => ListenPort::Auto,
                Some(port) => ListenPort::Fixed(port.try_into()?),
            };
            ivk.set_network_preferences(SetNetworkPreferencesInvoke {
                port: Some(port),
                ..Default::default()
            })
            .await
        }
        .await;
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            if let Err(error) = result {
                error!(%error, "could not save listen port");
                if let Ok(mut submit) = world.get_entity_mut(button) {
                    submit.remove::<InteractionDisabled>();
                }
                ui_widget::set_field_error(world, editor, Some(ui_widget::FieldError::SaveFailed(save_failed)));
                return;
            }
            for mut card in world.query::<&mut NetworkPreferenceControls>().iter_mut(world) {
                card.listen_port = port;
            }
            refresh_port_display(world);
            super::super::dialog_form::finish_submit(world, button, None);
        });
        Ok(cq)
    })
}

fn listen_port_validation_key(error: ListenPortValidationError) -> &'static str {
    match error {
        ListenPortValidationError::NotNumber => "startup-error-port-edit-validation-not-number",
        ListenPortValidationError::OutOfRange => "startup-error-port-edit-validation-out-of-range",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{i18n::build_i18n, invoke_sender::InvokeSender};
    use bevy::{ui::Checked, ui_widgets::ValueChange};
    use lianyin_share::structs::invoke::Ivk;

    #[derive(Resource, Default)]
    struct Tasks(Vec<AsyncTask>);

    #[tokio::test]
    async fn network_switches_use_the_mounted_snapshot_and_only_accept_the_current_save() {
        let (mut app, icons, i18n, _) = super::super::tests::client_list_app();
        app.insert_resource(i18n.clone()).init_resource::<Tasks>().add_observer(
            |mut event: On<AsyncTask>, mut tasks: ResMut<Tasks>| {
                tasks.0.push(AsyncTask(event.0.take()));
            },
        );
        let mut settings = BackendSettings {
            assisted_activation_receiving_enabled: false,
            enhanced_connection_enabled: true,
            ip_history_probe_enabled: false,
            ..default()
        };
        let world = app.world_mut();
        let card = world
            .spawn(network_settings_card(
                NetworkPreferencesView::new(&settings),
                icons,
                i18n,
            ))
            .id();
        world.flush();
        let controls = *world.get::<NetworkPreferenceControls>(card).unwrap();
        assert!(world.get::<Checked>(controls.receiving).is_none());
        assert!(world.get::<Checked>(controls.nat).is_some());
        assert!(world.get::<Checked>(controls.ip_history_probe).is_none());
        assert_eq!(controls.enhanced_scan.is_some(), cfg!(target_os = "android"));

        let start = |world: &mut World, enabled| {
            world
                .entity_mut(controls.ip_history_probe)
                .trigger(|source| ValueChange {
                    source,
                    value: enabled,
                    is_final: true,
                });
            world.flush();
            let mut task = world.resource_mut::<Tasks>().0.pop().unwrap();
            let (ivk_tx, rx) = tokio::sync::mpsc::channel(1);
            (tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx })), rx)
        };
        let (old, mut requests) = start(world, true);
        let Ivk::SetNetworkPreferences(old_reply, update) = requests.recv().await.unwrap() else {
            panic!("network preferences")
        };
        assert_eq!(
            update,
            SetNetworkPreferencesInvoke {
                ip_history_probe: Some(true),
                ..default()
            }
        );
        settings.assisted_activation_receiving_enabled = true;
        refresh_network_preferences(world, card, NetworkPreferencesView::new(&settings));
        assert!(world.get::<Checked>(controls.receiving).is_some());
        assert!(world.get::<InteractionDisabled>(controls.ip_history_probe).is_some());
        assert!(world.get::<Checked>(controls.ip_history_probe).is_none());

        settings.ip_history_probe_enabled = true;
        refresh_network_preferences(world, card, NetworkPreferencesView::new(&settings));
        assert!(world.get::<Checked>(controls.ip_history_probe).is_some());
        assert!(world.get::<InteractionDisabled>(controls.ip_history_probe).is_none());
        let (current, mut requests) = start(world, false);
        old_reply.send(Err(anyhow::anyhow!("stale"))).unwrap();
        old.await.unwrap().unwrap().apply(world);
        assert!(world.get::<InteractionDisabled>(controls.ip_history_probe).is_some());
        let Ivk::SetNetworkPreferences(reply, _) = requests.recv().await.unwrap() else {
            panic!("network preferences")
        };
        reply.send(Err(anyhow::anyhow!("synthetic write failure"))).unwrap();
        current.await.unwrap().unwrap().apply(world);
        assert!(world.get::<Checked>(controls.ip_history_probe).is_some());
        assert!(world.get::<InteractionDisabled>(controls.ip_history_probe).is_none());
    }

    #[tokio::test]
    async fn pairing_relay_status_snapshot_and_updates_keep_the_latest_value() {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, crate::ui::viewport::ViewportPlugin))
            .insert_resource(build_i18n("en"))
            .init_resource::<Tasks>()
            .add_observer(|mut event: On<AsyncTask>, mut tasks: ResMut<Tasks>| {
                tasks.0.push(AsyncTask(event.0.take()));
            });
        install_iroh_relay_status(&mut app);

        let world = app.world_mut();
        let i18n = world.resource::<crate::i18n::I18n>().clone();
        let open = |world: &mut World| {
            let root = world
                .spawn_empty()
                .with_children(|rows| {
                    mount_nat(rows, &i18n, true);
                })
                .id();
            world.flush();
            let label = crate::ui::catalog_refresh::descendants(world, root)
                .into_iter()
                .find(|entity| world.get::<IrohRelayStatusText>(*entity).is_some())
                .expect("relay status text");
            let mut task = world.resource_mut::<Tasks>().0.pop().expect("initial status read");
            let (ivk_tx, rx) = tokio::sync::mpsc::channel(1);
            let task = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx }));
            (label, task, rx)
        };
        let assert_status = |world: &World, label, expected| {
            assert_eq!(
                world.get::<Text>(label).unwrap().0,
                format!("Changes take effect after restarting · {expected}")
            );
        };
        let (first, task, mut rx) = open(world);
        assert_eq!(
            world.get::<Text>(first).unwrap().0,
            "Changes take effect after restarting"
        );
        let Ivk::GetIrohRelayStatus(reply) = rx.recv().await.unwrap() else {
            panic!("expected read-only relay status Invoke");
        };
        reply.send(Ok(IrohRelayStatus::Connecting)).unwrap();
        task.await.unwrap().unwrap().apply(world);
        assert_status(world, first, "Connecting");

        let (second, task, mut rx) = open(world);
        let Ivk::GetIrohRelayStatus(reply) = rx.recv().await.unwrap() else {
            panic!("expected freshly mounted row to read status");
        };
        world.trigger(IrohRelayStatusChanged(IrohRelayStatus::Connected));
        reply.send(Ok(IrohRelayStatus::Unavailable)).unwrap();
        task.await.unwrap().unwrap().apply(world);
        assert_status(world, first, "Connected");
        assert_status(world, second, "Connected");

        world.trigger(IrohRelayStatusChanged(IrohRelayStatus::Unavailable));
        assert_status(world, second, "Unavailable");
        world.trigger(IrohRelayStatusChanged(IrohRelayStatus::Disabled));
        assert_status(world, first, "Off");
        assert_status(world, second, "Off");
    }
}
