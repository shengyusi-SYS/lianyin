//! The two per-output membership preferences in audio settings.
use super::*;

#[derive(Component, Clone)]
pub(super) struct DeviceZonePolicyRow {
    device_id: String,
    remote: bool,
    saving: bool,
}

pub(crate) fn device_policy_row(device_id: String, remote: bool, label: String) -> impl Bundle {
    (
        DeviceZonePolicyRow {
            device_id,
            remote,
            saving: false,
        },
        bevy::ui::Node {
            flex_direction: bevy::ui::FlexDirection::Column,
            row_gap: bevy::ui::Val::Px(8.0),
            column_gap: bevy::ui::Val::Px(8.0),
            ..Default::default()
        },
        children![caption(label)],
    )
}

pub(super) fn load_device_policy(
    ev: On<Insert<DeviceZonePolicyRow>>,
    rows: Query<&DeviceZonePolicyRow>,
    mut commands: Commands,
    i18n: Res<I18n>,
) {
    let entity = ev.entity;
    let Ok(row) = rows.get(entity) else { return };
    let row = row.clone();
    let i18n = i18n.clone();
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let result = ivk
            .get_device_zone_join_policy(GetDeviceZoneJoinPolicyInvoke {
                device_id: row.device_id,
            })
            .await;
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            let Ok(mut root) = world.get_entity_mut(entity) else {
                return;
            };
            root.despawn_children();
            let Ok(policy) = result else {
                root.with_child(caption(i18n.t("zone-clients-unavailable")));
                root.with_child((
                    ui_widget::design_system::labelled_button(
                        (i18n.t("zone-clients-refresh")).into(),
                        ui_widget::design_system::ButtonKind::Secondary,
                        None,
                    ),
                    observe(
                        move |_: On<TapActivate>, mut commands: Commands, rows: Query<&DeviceZonePolicyRow>| {
                            if let Ok(row) = rows.get(entity) {
                                commands.entity(entity).insert(row.clone());
                            }
                        },
                    ),
                ));
                return;
            };
            let (key, enabled) = if row.remote {
                (
                    "settings-audio-allow-provider-join-zone",
                    policy.allow_provider_join_zone,
                )
            } else {
                ("settings-audio-require-zone-membership", policy.require_zone_membership)
            };
            let saving_message = i18n.t("settings-audio-zone-membership-policy-saving");
            let failed_message = i18n.t("settings-audio-zone-membership-policy-save-failed");
            let status = root.world_scope(|world| {
                world
                    .spawn((
                        Text::default(),
                        ui_widget::ui_text_font(13.0),
                        ui_widget::ThemeTextColor(tokens::TEXT_MUTED),
                        Node {
                            display: Display::None,
                            ..default()
                        },
                    ))
                    .id()
            });
            let description = if row.remote {
                String::new()
            } else {
                i18n.t("settings-audio-zone-membership-policy-desc")
            };
            root.with_child(crate::ui::widget::setting_row::settings_row_with_initial_switch(
                i18n.t(key),
                description,
                enabled,
                observe(
                    move |ev: On<ValueChange<bool>>,
                          mut commands: Commands,
                          mut rows: Query<&mut DeviceZonePolicyRow>| {
                        let Ok(mut row) = rows.get_mut(entity) else { return };
                        if row.saving {
                            return;
                        }
                        row.saving = true;
                        let button = ev.event_target();
                        commands.entity(button).insert(InteractionDisabled);
                        let saving_message = saving_message.clone();
                        let failed_message = failed_message.clone();
                        commands.queue(move |world: &mut World| {
                            set_save_status(world, status, Some(saving_message), false);
                        });
                        let device_id = row.device_id.clone();
                        let enabled = ev.value;
                        commands.trigger(AsyncTask::spawn(async move |ivk| {
                            let result = ivk
                                .set_device_zone_join_policy(SetDeviceZoneJoinPolicyInvoke { device_id, enabled })
                                .await;
                            let mut cq = CommandQueue::default();
                            cq.push(move |world: &mut World| {
                                let Some(mut row) = world.get_mut::<DeviceZonePolicyRow>(entity) else {
                                    return;
                                };
                                row.saving = false;
                                let remote = row.remote;
                                let Ok(mut toggle) = world.get_entity_mut(button) else {
                                    return;
                                };
                                toggle.remove::<InteractionDisabled>();
                                match result {
                                    Ok(policy) => {
                                        if if remote {
                                            policy.allow_provider_join_zone
                                        } else {
                                            policy.require_zone_membership
                                        } {
                                            toggle.insert(Checked);
                                        } else {
                                            toggle.remove::<Checked>();
                                        }
                                        set_save_status(world, status, None, false);
                                    }
                                    Err(error) => {
                                        tracing::warn!(%error, "Unable to save output membership policy");
                                        set_save_status(world, status, Some(failed_message), true);
                                    }
                                }
                            });
                            Ok(cq)
                        }));
                    },
                ),
            ));
            root.add_child(status);
        });
        Ok(cq)
    }));
}

fn set_save_status(world: &mut World, label: Entity, message: Option<String>, failed: bool) {
    let Ok(mut label) = world.get_entity_mut(label) else {
        return;
    };
    let display = if message.is_some() {
        Display::Flex
    } else {
        Display::None
    };
    if let Some(mut node) = label.get_mut::<Node>() {
        node.display = display;
    }
    if let Some(message) = message {
        label.insert((
            Text::new(message),
            ui_widget::ThemeTextColor(if failed {
                tokens::COLOR_DANGER
            } else {
                tokens::TEXT_MUTED
            }),
        ));
    }
}
