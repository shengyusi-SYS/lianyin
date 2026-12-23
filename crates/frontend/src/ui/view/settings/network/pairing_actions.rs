use bevy::{ecs::spawn::SpawnWith, prelude::*, ui_widgets::observe};
use bevy_flair::prelude::ClassList;
use lianyin_share::structs::invoke::InvokeSenderTrait;
use ui_widget::{
    TapActivate,
    design_system::{self as ds, ButtonKind},
};

use crate::{i18n::I18n, plugin::AsyncTask, plugin::svg_icon::SvgIconsArc};

use super::{OpenAddDeviceDialog, OpenPairingQrDialog};

pub(crate) fn device_pairing_actions(icons: SvgIconsArc, i18n: I18n, qr_owner: Option<Entity>) -> impl Bundle {
    let onboarding = qr_owner.is_some();
    (
        ClassList::new("ly-device-pairing-actions"),
        Node {
            flex_wrap: FlexWrap::Wrap,
            align_items: AlignItems::Center,
            min_width: Val::ZERO,
            row_gap: Val::Px(6.0),
            column_gap: Val::Px(8.0),
            ..default()
        },
        Children::spawn(SpawnWith(move |actions: &mut ChildSpawner| {
            if let Some(owner) = qr_owner {
                actions.spawn(connection_device_qr(owner, &icons, &i18n));
            }
            #[cfg(any(target_os = "android", target_os = "ios"))]
            if !onboarding {
                actions.spawn((
                    ds::labelled_button(i18n.t("pairing-scan"), ButtonKind::Ghost, Some(icons.scan_line())),
                    observe(|event: On<TapActivate>, mut commands: Commands| {
                        commands.trigger(OpenAddDeviceDialog {
                            opener: Some(event.entity),
                            scan_immediately: true,
                            ..default()
                        });
                    }),
                ));
            }
            actions.spawn((
                ds::labelled_button(i18n.t("pairing-add-device"), ButtonKind::Secondary, Some(icons.plus())),
                observe(move |event: On<TapActivate>, mut commands: Commands| {
                    commands.trigger(OpenAddDeviceDialog {
                        opener: Some(event.entity),
                        onboarding,
                        ..default()
                    });
                }),
            ));
        })),
    )
}

pub(crate) fn connection_device_qr(owner: Entity, icons: &SvgIconsArc, i18n: &I18n) -> impl Bundle + use<> {
    (
        ds::labelled_button(
            i18n.t("settings-network-device-qr-title"),
            ButtonKind::Ghost,
            Some(icons.qr_code()),
        ),
        observe(move |_: On<TapActivate>, mut commands: Commands| {
            commands.trigger(AsyncTask::spawn(move |ivk| async move {
                let identity = ivk.get_local_identity().await?;
                let mut queue = bevy::ecs::world::CommandQueue::default();
                queue.push(move |world: &mut World| {
                    if world.get_entity(owner).is_ok() {
                        world.trigger(OpenPairingQrDialog {
                            local_id: identity.public_key,
                        });
                    }
                });
                Ok(queue)
            }));
        }),
    )
}
