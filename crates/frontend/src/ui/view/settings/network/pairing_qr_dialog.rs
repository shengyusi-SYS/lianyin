//! Display the local pairing target using the same format accepted by the scanner.

use std::net::SocketAddr;

use bevy::{
    asset::RenderAssetUsages,
    ecs::{spawn::SpawnWith, world::CommandQueue},
    image::ImageSampler,
    prelude::*,
    render::render_resource::{Extent3d, TextureDimension, TextureFormat},
    ui::ScrollPosition,
    ui_widgets::{Activate, observe},
};
use lianyin_share::{pairing_target::PairingTarget, structs::invoke::InvokeSenderTrait};
use qrcodegen::{QrCode, QrCodeEcc};
use ui_widget::{DialogBody, SelectChanged, SelectOption, SelectOptions, SelectProps, ShowToast};

use crate::{
    i18n::I18n,
    plugin::{AsyncTask, svg_icon::ResSvgIcons},
    ui::popup::PopupLayer,
};

use super::OpenPairingQrDialog;
use ui_widget::DialogForm;

const DEVICE_ID_OPTION: &str = "device-id";
const QUIET_ZONE: i32 = 4;

#[derive(Component)]
struct PairingQrImage;

#[derive(Component)]
struct PairingQrChoice(PairingTarget);

impl PairingQrChoice {
    fn clipboard_text(&self) -> String {
        match self.0.direct_address {
            Some(address) => address.to_string(),
            None => self.0.endpoint_id.to_string(),
        }
    }
}

pub(crate) fn on_open_pairing_qr_dialog(
    ev: On<OpenPairingQrDialog>,
    mut commands: Commands,
    icons: Res<ResSvgIcons>,
    i18n: Res<I18n>,
    mut images: ResMut<Assets<Image>>,
    popup_layers: Query<Entity, With<PopupLayer>>,
) {
    let Ok(popup_layer) = popup_layers.single() else { return };
    let Ok(id) = PairingTarget::parse_device_id(&ev.local_id) else {
        return;
    };
    let target = PairingTarget {
        endpoint_id: id,
        direct_address: None,
    };
    let Ok(image) = qr_texture(target) else { return };
    let handle = images.add(image);
    let id_option = i18n.t("pairing-mode-device-id");
    let copy_label = i18n.t("pairing-copy-target");
    let copy_icon = icons.icons.copy();
    let chevron = icons.icons.chevron_down().0;

    ui_widget::spawn_form_dialog(
        &mut commands,
        popup_layer,
        &i18n.t("settings-network-device-qr-title"),
        i18n.t("settings-network-device-qr-hint"),
        420.0,
        (i18n.t("close"), icons.icons.x()),
        SpawnWith(move |body: &mut ChildSpawner| {
            body.spawn((
                Node {
                    width: Val::Px(192.0),
                    max_width: Val::Percent(100.0),
                    aspect_ratio: Some(1.0),
                    border_radius: BorderRadius::all(Val::Px(8.0)),
                    align_self: AlignSelf::Center,
                    flex_shrink: 0.0,
                    ..default()
                },
                ImageNode::new(handle).with_mode(bevy::ui::widget::NodeImageMode::Stretch),
                PairingQrImage,
            ));
            let choice = body
                .spawn(ui_widget::select(
                    SelectProps {
                        options: qr_choices(&id_option, []),
                        selected: Some(DEVICE_ID_OPTION.into()),
                        dropdown_max_height: Some(196.0),
                        chevron: Some(chevron),
                        ..default()
                    },
                    (PairingQrChoice(target), observe(on_qr_choice_changed)),
                ))
                .id();
            body.world_mut()
                .commands()
                .trigger(pairing_addresses_task(choice, id_option));
        }),
        SpawnWith(move |footer: &mut ChildSpawner| {
            footer.spawn((
                ui_widget::design_system::labelled_button(
                    copy_label,
                    ui_widget::design_system::ButtonKind::Secondary,
                    Some(copy_icon),
                ),
                observe(on_copy_qr_target),
            ));
        }),
    );
}

fn on_copy_qr_target(
    ev: On<Activate>,
    mut commands: Commands,
    form: DialogForm,
    choices: Query<&PairingQrChoice>,
    i18n: Res<I18n>,
    #[cfg(not(any(target_os = "android", target_os = "ios")))] mut clipboard: ResMut<bevy::clipboard::Clipboard>,
) {
    let Some(choice) = form
        .field(ev.entity, |entity| choices.contains(*entity))
        .and_then(|entity| choices.get(entity).ok())
    else {
        return;
    };
    let text = choice.clipboard_text();
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    let copied = clipboard.set_text(&text).is_ok();
    #[cfg(any(target_os = "android", target_os = "ios"))]
    let copied = super::pairing_scan::copy_to_clipboard(&text);
    let toast = if copied {
        ShowToast::success(i18n.t("pairing-copied-target"))
    } else {
        ShowToast::warning(i18n.t("pairing-copy-error"))
    };
    commands.trigger(toast);
}

fn pairing_addresses_task(choice: Entity, id_option: String) -> AsyncTask {
    AsyncTask::spawn(async move |ivk| {
        let mut cq = CommandQueue::default();
        if let Ok(addresses) = ivk.get_local_pairing_addresses().await {
            cq.push(move |world: &mut World| {
                if let Some(mut options) = world.get_mut::<SelectOptions>(choice) {
                    options.0 = qr_choices(&id_option, addresses);
                }
            });
        }
        Ok(cq)
    })
}

fn on_qr_choice_changed(
    ev: On<SelectChanged>,
    mut targets: Query<&mut PairingQrChoice>,
    options: Query<&SelectOptions>,
    form: DialogForm,
    mut images: ResMut<Assets<Image>>,
    mut qr: Query<&mut ImageNode, With<PairingQrImage>>,
    parents: Query<&ChildOf>,
    mut body_scroll: Query<&mut ScrollPosition, With<DialogBody>>,
) {
    let (Ok(mut choice), Ok(options)) = (targets.get_mut(ev.source), options.get(ev.source)) else {
        return;
    };
    if !options.0.iter().any(|option| option.value == ev.value) {
        return;
    }
    let Some(target) = qr_target(choice.0, &ev.value) else {
        return;
    };
    let Some(entity) = form.field(ev.source, |entity| qr.contains(*entity)) else {
        return;
    };
    if let (Ok(mut image_node), Ok(image)) = (qr.get_mut(entity), qr_texture(target)) {
        image_node.image = images.add(image);
        choice.0 = target;
        if let Ok(parent) = parents.get(ev.source)
            && let Ok(mut scroll) = body_scroll.get_mut(parent.parent())
        {
            scroll.y = 0.0;
        }
    }
}

fn qr_choices(id_label: &str, addresses: impl IntoIterator<Item = SocketAddr>) -> Vec<SelectOption> {
    std::iter::once(SelectOption::new(DEVICE_ID_OPTION, id_label))
        .chain(addresses.into_iter().map(|address| {
            let label = address.to_string();
            SelectOption::new(label.clone(), label)
        }))
        .collect()
}

fn qr_target(base: PairingTarget, value: &str) -> Option<PairingTarget> {
    let address = if value == DEVICE_ID_OPTION {
        None
    } else {
        Some(value.parse().ok()?)
    };
    PairingTarget::new(base.endpoint_id, address).ok()
}

fn qr_texture(target: PairingTarget) -> Result<Image, qrcodegen::DataTooLong> {
    let qr = QrCode::encode_text(&target.encode_qr(), QrCodeEcc::Medium)?;
    let size = qr.size() + QUIET_ZONE * 2;
    let mut rgba = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let color = if qr.get_module(x - QUIET_ZONE, y - QUIET_ZONE) {
                0
            } else {
                255
            };
            rgba.extend_from_slice(&[color, color, color, 255]);
        }
    }
    let mut image = Image::new(
        Extent3d {
            width: size as u32,
            height: size as u32,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        rgba,
        TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::RENDER_WORLD,
    );
    image.sampler = ImageSampler::nearest();
    Ok(image)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairing_dialog_copies_the_current_qr_target_as_plain_text() {
        let id = "66cd608b928b88e50e0efeaa33faf1c43cefe07294b0b87e9fe0aba6a3cf7633";
        let endpoint_id = PairingTarget::parse_device_id(id).unwrap();
        let ipv4 = "192.0.2.8:12121";
        let ipv6 = "[2001:db8::9]:12121";
        let mut world = World::new();
        world.init_resource::<Assets<Image>>();
        let overlay = world.spawn(ui_widget::DialogOverlay).id();
        let body = world.spawn((DialogBody, ChildOf(overlay))).id();
        world.spawn((PairingQrImage, ImageNode::default(), ChildOf(body)));
        let source = world
            .spawn((
                PairingQrChoice(PairingTarget::new(endpoint_id, None).unwrap()),
                SelectOptions(qr_choices("Device ID", [ipv4.parse().unwrap(), ipv6.parse().unwrap()])),
                ChildOf(body),
            ))
            .observe(on_qr_choice_changed)
            .id();
        assert_eq!(world.get::<PairingQrChoice>(source).unwrap().clipboard_text(), id);
        for (selection, expected) in [(ipv4, ipv4), (ipv6, ipv6), ("unlisted", ipv6), (DEVICE_ID_OPTION, id)] {
            world.trigger(SelectChanged {
                source,
                value: selection.into(),
            });
            world.flush();
            assert_eq!(world.get::<PairingQrChoice>(source).unwrap().clipboard_text(), expected);
        }
    }

    #[test]
    fn pairing_dialog_qr_defaults_to_id_and_replaces_the_selected_address() {
        let endpoint_id =
            PairingTarget::parse_device_id("66cd608b928b88e50e0efeaa33faf1c43cefe07294b0b87e9fe0aba6a3cf7633").unwrap();
        let base = PairingTarget::new(endpoint_id, None).unwrap();
        assert_eq!(qr_choices("Device ID", []).len(), 1);
        let a = "192.0.2.8:12121".parse().unwrap();
        let b = "[2001:db8::9]:12121".parse().unwrap();
        let choices = qr_choices("Device ID", [a, b]);
        assert_eq!(choices[0].value, DEVICE_ID_OPTION);
        let target_a = qr_target(base, &choices[1].value).unwrap();
        let target_b = qr_target(target_a, &choices[2].value).unwrap();
        assert_eq!(
            PairingTarget::parse_qr(&target_a.encode_qr()).unwrap().direct_address,
            Some(a)
        );
        assert_eq!(
            PairingTarget::parse_qr(&target_b.encode_qr()).unwrap().direct_address,
            Some(b)
        );
        assert_eq!(qr_target(target_b, &choices[0].value), Some(base));
        let image = qr_texture(base).unwrap();
        let width = image.width() as usize;
        for row in image
            .data
            .as_ref()
            .unwrap()
            .chunks_exact(width * 4)
            .take(QUIET_ZONE as usize)
        {
            assert!(row.iter().all(|byte| *byte == 255));
        }
    }
}
