//! 设备详情中的直连地址维护弹窗。

use bevy::{
    ecs::{spawn::SpawnWith, world::CommandQueue},
    prelude::*,
    ui_widgets::{Activate, observe},
};
use lianyin_share::structs::invoke::{ConnectDirectInvoke, ConnectDirectStatus, InvokeSenderTrait};
use ui_widget::{ThemeBackgroundColor, ThemeTextColor, tokens};

use crate::{
    plugin::{AsyncTask, svg_icon::ResSvgIcons},
    ui::popup::PopupLayer,
};

use super::super::dialog_form::DialogForm;
use super::{
    OpenAddDirectDialog,
    connection_feedback::{StatusKind, show_connecting_status, show_result_status},
};

#[derive(Component)]
struct StatusArea;

pub(crate) fn on_open_add_direct_dialog(
    _ev: On<OpenAddDirectDialog>,
    mut commands: Commands,
    icons: Res<ResSvgIcons>,
    i18n: Res<crate::i18n::I18n>,
    popup_layers: Query<Entity, With<PopupLayer>>,
) {
    let Ok(popup_layer) = popup_layers.single() else {
        warn!("PopupLayer not found");
        return;
    };

    let icons_arc = icons.icons.clone();
    let title = i18n.t("direct-dialog-title");
    let desc_text = i18n.t("direct-dialog-desc");
    let address_label = i18n.t("direct-dialog-address-label");
    let address_placeholder = i18n.t("direct-dialog-address-placeholder");
    let hint_text = i18n.t("direct-dialog-format-hint");
    let security_text = i18n.t("direct-dialog-security");
    let cancel_label = i18n.t("cancel");
    let connect_label = i18n.t("button-connect");

    ui_widget::spawn_dialog_with_footer(
        &mut commands,
        popup_layer,
        title.as_str(),
        420.0,
        icons_arc.x(),
        // Body
        SpawnWith(move |body: &mut ChildSpawner| {
            // 描述文本
            body.spawn((
                Text::new(desc_text),
                (
                    Node {
                        margin: UiRect::bottom(Val::Px(12.0)),
                        ..default()
                    },
                    TextFont {
                        font_size: bevy::text::FontSize::Px(12.0),
                        ..default()
                    },
                ),
                ThemeTextColor(tokens::TEXT_SECONDARY),
            ));

            // 地址输入字段
            body.spawn(ui_widget::dialog_field(
                address_label.as_str(),
                ui_widget::dialog_input(ui_widget::TextInputProps {
                    placeholder: address_placeholder,
                    ..crate::ui::widget::user_text_input::direct_address()
                }),
            ));

            // 格式提示
            body.spawn((
                Text::new(hint_text),
                (
                    Node {
                        margin: UiRect::top(Val::Px(4.0)),
                        ..default()
                    },
                    TextFont {
                        font_size: bevy::text::FontSize::Px(10.0),
                        ..default()
                    },
                ),
                ThemeTextColor(tokens::TEXT_MUTED),
            ));

            // 状态提示区域（初始为空）
            body.spawn((
                StatusArea,
                Node {
                    flex_direction: FlexDirection::Column,
                    margin: UiRect::top(Val::Px(12.0)),
                    ..default()
                },
            ));

            // 安全提示
            body.spawn((
                Node {
                    margin: UiRect::top(Val::Px(12.0)),
                    padding: UiRect::axes(Val::Px(12.0), Val::Px(8.0)),
                    border_radius: BorderRadius::all(Val::Px(8.0)),
                    ..default()
                },
                ThemeBackgroundColor(tokens::BG_SECONDARY),
                children![(
                    Text::new(security_text),
                    TextFont {
                        font_size: bevy::text::FontSize::Px(10.0),
                        ..default()
                    },
                    ThemeTextColor(tokens::TEXT_MUTED),
                )],
            ));
        }),
        // Footer
        Some(SpawnWith(move |footer: &mut ChildSpawner| {
            // 取消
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
            // 连接
            footer.spawn((
                ui_widget::design_system::labelled_button(
                    (connect_label).into(),
                    ui_widget::design_system::ButtonKind::Primary,
                    None,
                ),
                observe(
                    move |ev: On<Activate>,
                          mut commands: Commands,
                          form: DialogForm,
                          statuses: Query<(), With<StatusArea>>,
                          i18n: Res<crate::i18n::I18n>| {
                        let button = ev.entity;
                        let Some(address) = form.text(button) else { return };
                        let Some(status) = form.field(button, |entity| statuses.contains(*entity)) else {
                            return;
                        };
                        let Ok(address) = lianyin_share::user_text::normalize_direct_address(address) else {
                            let message = i18n.t("settings-network-invalid-direct-address");
                            commands.queue(move |world: &mut World| {
                                show_result_status(world, status, StatusKind::Error, &message, "", "");
                            });
                            return;
                        };

                        // 显示连接中状态
                        commands.entity(button).insert(bevy::ui::InteractionDisabled);
                        show_connecting_status(&mut commands, status, "direct-dialog-connecting");

                        // 发起连接
                        commands.trigger(connect_direct_task(address, status, button));
                    },
                ),
            ));
        })),
    );
}

fn connect_direct_task(address: String, status: Entity, button: Entity) -> AsyncTask {
    AsyncTask::spawn(async move |ivk| {
        let result = ivk.connect_direct(ConnectDirectInvoke { address }).await;
        let (view, name) = match result {
            Ok(response) => {
                let name = response
                    .client_info
                    .as_ref()
                    .map(|client| {
                        if client.nickname.is_empty() {
                            client.display_name.clone()
                        } else {
                            client.nickname.clone()
                        }
                    })
                    .unwrap_or_default();
                (direct_connect_status_view(response.status), name)
            }
            Err(_) => (direct_connect_error_view(), String::new()),
        };
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            let Ok(mut submit) = world.get_entity_mut(button) else {
                return;
            };
            submit.remove::<bevy::ui::InteractionDisabled>();
            let i18n = world.resource::<crate::i18n::I18n>();
            let title = i18n.t(view.title_key);
            let hint = view.hint_key.map(|key| i18n.t(key)).unwrap_or_default();
            show_result_status(world, status, view.kind, &title, &name, &hint);
        });
        Ok(cq)
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DirectConnectStatusView {
    kind: StatusKind,
    title_key: &'static str,
    hint_key: Option<&'static str>,
}

fn direct_connect_status_view(status: ConnectDirectStatus) -> DirectConnectStatusView {
    match status {
        ConnectDirectStatus::NewDevice => DirectConnectStatusView {
            kind: StatusKind::Success,
            title_key: "direct-dialog-result-new-device",
            hint_key: Some("direct-dialog-result-new-device-hint"),
        },
        ConnectDirectStatus::Merged => DirectConnectStatusView {
            kind: StatusKind::Info,
            title_key: "direct-dialog-result-merged",
            hint_key: Some("direct-dialog-result-merged-hint"),
        },
        ConnectDirectStatus::AlreadyExists => DirectConnectStatusView {
            kind: StatusKind::Warning,
            title_key: "direct-dialog-result-already-exists",
            hint_key: None,
        },
        ConnectDirectStatus::Blocked => DirectConnectStatusView {
            kind: StatusKind::Error,
            title_key: "direct-dialog-result-blocked",
            hint_key: None,
        },
    }
}

fn direct_connect_error_view() -> DirectConnectStatusView {
    DirectConnectStatusView {
        kind: StatusKind::Error,
        title_key: "direct-dialog-result-error",
        hint_key: Some("generic-error-hint"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{i18n::build_i18n, invoke_sender::InvokeSender};
    use lianyin_share::structs::invoke::Ivk;

    #[test]
    fn direct_connect_status_view_covers_new_device() {
        assert_eq!(
            direct_connect_status_view(ConnectDirectStatus::NewDevice),
            DirectConnectStatusView {
                kind: StatusKind::Success,
                title_key: "direct-dialog-result-new-device",
                hint_key: Some("direct-dialog-result-new-device-hint"),
            }
        );
    }

    #[test]
    fn direct_connect_status_view_covers_merged() {
        assert_eq!(
            direct_connect_status_view(ConnectDirectStatus::Merged),
            DirectConnectStatusView {
                kind: StatusKind::Info,
                title_key: "direct-dialog-result-merged",
                hint_key: Some("direct-dialog-result-merged-hint"),
            }
        );
    }

    #[test]
    fn direct_connect_status_view_covers_already_exists() {
        assert_eq!(
            direct_connect_status_view(ConnectDirectStatus::AlreadyExists),
            DirectConnectStatusView {
                kind: StatusKind::Warning,
                title_key: "direct-dialog-result-already-exists",
                hint_key: None,
            }
        );
    }

    #[test]
    fn direct_connect_status_view_covers_blocked() {
        assert_eq!(
            direct_connect_status_view(ConnectDirectStatus::Blocked),
            DirectConnectStatusView {
                kind: StatusKind::Error,
                title_key: "direct-dialog-result-blocked",
                hint_key: None,
            }
        );
    }

    #[test]
    fn direct_connect_status_view_error_view_uses_error_status() {
        assert_eq!(
            direct_connect_error_view(),
            DirectConnectStatusView {
                kind: StatusKind::Error,
                title_key: "direct-dialog-result-error",
                hint_key: Some("generic-error-hint"),
            }
        );
    }

    #[tokio::test]
    async fn direct_connect_error_ui_hides_address_and_transport_error() {
        const ADDRESS_SENTINEL: &str = "private-address-sentinel.invalid:54321";
        const ERROR_SENTINEL: &str = "transport-error-sentinel";

        let mut app = App::new();
        app.insert_resource(build_i18n("en"));
        let status = app.world_mut().spawn(StatusArea).id();
        let button = app.world_mut().spawn_empty().id();
        let other = app.world_mut().spawn(StatusArea).id();
        let mut task = connect_direct_task(ADDRESS_SENTINEL.to_string(), status, button);
        let run = task.0.take().expect("direct connect task body");
        let (ivk_tx, mut ivk_rx) = tokio::sync::mpsc::channel(1);
        let invocation = tokio::spawn(run(InvokeSender { ivk_tx }));

        match ivk_rx.recv().await.expect("connect direct invoke") {
            Ivk::ConnectDirect(reply, params) => {
                assert_eq!(params.address, ADDRESS_SENTINEL);
                reply
                    .send(Err(anyhow::anyhow!(ERROR_SENTINEL)))
                    .expect("send synthetic transport failure");
            }
            _ => panic!("expected ConnectDirect"),
        }

        let mut cq = invocation
            .await
            .expect("direct connect task joins")
            .expect("direct connect command queue");
        cq.apply(app.world_mut());
        assert!(app.world().get::<Children>(other).is_none());

        let displayed = app
            .world_mut()
            .query::<&Text>()
            .iter(app.world())
            .map(|text| text.0.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(displayed.contains(&build_i18n("en").t("direct-dialog-result-error")));
        assert!(displayed.contains(&build_i18n("en").t("generic-error-hint")));
        assert!(!displayed.contains(ADDRESS_SENTINEL));
        assert!(!displayed.contains(ERROR_SENTINEL));
    }
}
