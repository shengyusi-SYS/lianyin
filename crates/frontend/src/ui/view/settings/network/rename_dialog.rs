//! 重命名弹窗 — 本机名称修改、远程客户端备注名修改

use crate::plugin::{AsyncTask, svg_icon::ResSvgIcons};
use bevy::{
    ecs::{spawn::SpawnWith, world::CommandQueue},
    prelude::*,
    text::{EditableText, TextEditChange},
    ui::InteractionDisabled,
    ui_widgets::{Activate, observe},
};
use lianyin_share::structs::invoke::{InvokeSenderTrait, UpdateDisplayNameInvoke, UpdatePeerNicknameInvoke};

use crate::ui::popup::PopupLayer;

use super::super::dialog_form::{DialogForm, finish_submit};
use super::{OpenRemoteRenameDialog, OpenRenameDialog};

#[derive(Clone)]
enum RenameTarget {
    Local,
    Remote(String),
}

impl RenameTarget {
    fn normalized(&self, value: &str) -> Result<String, lianyin_share::user_text::UserTextValidationError> {
        match self {
            Self::Local => lianyin_share::user_text::normalize_required_name(value),
            Self::Remote(_) => lianyin_share::user_text::normalize_optional_name(value),
        }
    }
}

#[derive(Component)]
struct RenameSubmit {
    target: RenameTarget,
    previous: String,
    busy: bool,
}

pub(crate) fn on_open_rename_dialog(
    _: On<OpenRenameDialog>,
    mut commands: Commands,
    icons: Res<ResSvgIcons>,
    i18n: Res<crate::i18n::I18n>,
    layers: Query<Entity, With<PopupLayer>>,
    names: Query<&Text, With<super::LocalClientDisplayName>>,
    identity: Query<&super::PairingLocalDeviceId>,
) {
    let Ok(layer) = layers.single() else { return };
    let current = identity
        .single()
        .ok()
        .and_then(|id| id.0.as_ref())
        .and_then(|_| names.single().ok())
        .map(|text| text.0.clone())
        .unwrap_or_default();
    open_rename(&mut commands, layer, &icons, &i18n, RenameTarget::Local, current, None);
}

pub(crate) fn on_open_remote_rename_dialog(
    ev: On<OpenRemoteRenameDialog>,
    mut commands: Commands,
    icons: Res<ResSvgIcons>,
    i18n: Res<crate::i18n::I18n>,
    layers: Query<Entity, With<PopupLayer>>,
) {
    let Ok(layer) = layers.single() else { return };
    open_rename(
        &mut commands,
        layer,
        &icons,
        &i18n,
        RenameTarget::Remote(ev.endpoint_id.clone()),
        ev.current_nickname.clone(),
        Some(ev.original_name.clone()),
    );
}

fn open_rename(
    commands: &mut Commands,
    layer: Entity,
    icons: &ResSvgIcons,
    i18n: &crate::i18n::I18n,
    target: RenameTarget,
    previous: String,
    description: Option<String>,
) {
    use ui_widget::design_system::{ButtonKind, labelled_button};
    let (title, field, placeholder, props) = match target {
        RenameTarget::Local => (
            "rename-dialog-local-title",
            "rename-dialog-local-field",
            "rename-dialog-local-placeholder",
            crate::ui::widget::user_text_input::required_name(),
        ),
        RenameTarget::Remote(_) => (
            "rename-dialog-remote-title",
            "rename-dialog-remote-field",
            "rename-dialog-remote-placeholder",
            crate::ui::widget::user_text_input::optional_name(),
        ),
    };
    let input = ui_widget::TextInputProps {
        initial_value: previous.clone(),
        placeholder: i18n.t(placeholder),
        ..props
    };
    let field = i18n.t(field);
    let body = SpawnWith(move |body: &mut ChildSpawner| {
        body.spawn(ui_widget::dialog_field(
            &field,
            (
                ui_widget::dialog_input(input),
                bevy::input_focus::AutoFocus,
                observe(on_rename_edited),
            ),
        ));
    });
    let cancel = i18n.t("cancel");
    let save = i18n.t("save");
    let footer = SpawnWith(move |footer: &mut ChildSpawner| {
        footer.spawn((
            labelled_button(cancel, ButtonKind::Ghost, None),
            observe(|ev: On<Activate>, mut commands: Commands| {
                commands.trigger(ui_widget::RequestDialogClose { entity: ev.entity })
            }),
        ));
        footer.spawn((
            labelled_button(save, ButtonKind::Primary, None),
            RenameSubmit {
                target,
                previous,
                busy: false,
            },
            InteractionDisabled,
            observe(
                |ev: On<Activate>, mut commands: Commands, form: DialogForm, mut submits: Query<&mut RenameSubmit>| {
                    let button = ev.entity;
                    let Ok(mut submit) = submits.get_mut(button) else {
                        return;
                    };
                    let Some(value) = form.text(button).and_then(|s| submit.target.normalized(s).ok()) else {
                        return;
                    };
                    if submit.busy || value == submit.previous {
                        return;
                    }
                    submit.busy = true;
                    commands.entity(button).insert(InteractionDisabled);
                    commands.trigger(rename_task(submit.target.clone(), value, button));
                },
            ),
        ));
    });
    if let Some(description) = description {
        ui_widget::spawn_form_dialog(
            commands,
            layer,
            &i18n.t(title),
            description,
            420.0,
            icons.icons.x(),
            body,
            footer,
        );
    } else {
        ui_widget::spawn_dialog_with_footer(
            commands,
            layer,
            &i18n.t(title),
            420.0,
            icons.icons.x(),
            body,
            Some(footer),
        );
    }
}

fn on_rename_edited(
    event: On<TextEditChange>,
    form: DialogForm,
    inputs: Query<&EditableText>,
    submits: Query<(&RenameSubmit, Has<InteractionDisabled>)>,
    mut commands: Commands,
) {
    let input = event.event_target();
    let Some(button) = form.field(input, |id| submits.contains(*id)) else {
        return;
    };
    let (Ok(value), Ok((submit, disabled))) = (inputs.get(input), submits.get(button)) else {
        return;
    };
    let enabled = !submit.busy
        && submit
            .target
            .normalized(&value.value())
            .is_ok_and(|v| v != submit.previous);
    if enabled && disabled {
        commands.entity(button).remove::<InteractionDisabled>();
    } else if !enabled && !disabled {
        commands.entity(button).insert(InteractionDisabled);
    }
}

fn rename_task(target: RenameTarget, value: String, button: Entity) -> AsyncTask {
    AsyncTask::spawn(async move |ivk| {
        let remote = matches!(target, RenameTarget::Remote(_));
        let result = match target {
            RenameTarget::Local => ivk
                .update_display_name(UpdateDisplayNameInvoke { display_name: value })
                .await
                .map(|_| ()),
            RenameTarget::Remote(endpoint_id) => ivk
                .update_peer_nickname(UpdatePeerNicknameInvoke {
                    endpoint_id,
                    nickname: value,
                })
                .await
                .map(|_| ()),
        };
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            if remote && result.is_ok() {
                crate::emit_handler::request_client_snapshot(&mut world.commands());
            }
            if let Some(mut submit) = world.get_mut::<RenameSubmit>(button) {
                submit.busy = false;
            }
            finish_submit(world, button, result.err().map(|_| "settings-network-name-save-failed"));
        });
        Ok(cq)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::invoke_sender::InvokeSender;
    use lianyin_share::structs::invoke::Ivk;

    #[derive(Resource, Default)]
    struct SnapshotRequests(usize);

    // T2/default: verifies the write completion requests a client snapshot,
    // without starting the backend, loading user settings or creating a window.
    #[tokio::test]
    async fn remote_rename_refreshes_cards_only_after_success() {
        for success in [false, true] {
            let mut task = rename_task(
                RenameTarget::Remote("peer-a".into()),
                "New alias".into(),
                Entity::PLACEHOLDER,
            );
            let (ivk_tx, mut ivk_rx) = tokio::sync::mpsc::channel(1);
            let invocation = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx }));
            match ivk_rx.recv().await.unwrap() {
                Ivk::UpdatePeerNickname(reply, params) => {
                    assert_eq!(params.nickname, "New alias");
                    reply
                        .send(if success {
                            Ok(())
                        } else {
                            Err(anyhow::anyhow!("synthetic write failure"))
                        })
                        .unwrap();
                }
                _ => panic!("expected nickname write"),
            }
            let result = invocation.await.unwrap();
            let mut app = App::new();
            app.init_resource::<SnapshotRequests>().add_observer(
                |_: On<crate::emit_handler::NetworkRefreshRequested>, mut requests: ResMut<SnapshotRequests>| {
                    requests.0 += 1;
                },
            );
            match result {
                Ok(mut cq) => cq.apply(app.world_mut()),
                Err(_) => assert!(!success),
            }
            assert_eq!(app.world().resource::<SnapshotRequests>().0, usize::from(success));
        }
    }
}
