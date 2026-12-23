//! 通用添加设备弹窗及其查找结果卡片。

use crate::{
    i18n::I18n,
    lifecycle::NetworkStatusResource,
    plugin::{AsyncTask, DeferredTask, svg_icon::ResSvgIcons},
    ui::{
        popup::{PopupLayer, submit_form_on_enter},
        ui_event::{DiscoveryCandidatesChanged, NetworkRelationshipsRefreshed},
    },
};
use bevy::{
    ecs::world::CommandQueue,
    input_focus::{FocusCause, InputFocus},
    prelude::*,
    text::{EditableText, TextEditChange},
    ui::InteractionDisabled,
    ui_widgets::{Activate, observe},
};
use lianyin_share::structs::{
    commercial_authorization::{CommercialAccessView, DiscoveryCandidateInfo},
    identity::PeerRelationViewKind,
    invoke::{
        CancelFindDeviceInvoke, DiscoveredClientInfo, FindDeviceFailure, FindDeviceInvoke, FindDeviceReturn,
        FoundDevice, InvokeSenderTrait,
    },
};
use ui_widget::{ThemeTextColor, design_system as ds, tokens};
use uuid::Uuid;

use super::super::{commercial_authorization::CommercialAuthorizationUiState, dialog_form::DialogForm};
use super::connection_feedback::{StatusKind, show_connecting_status, show_result_status};
use super::pairing_scan::PairingDraft;
use super::remote_card::{
    RemoteClientCardSource, RemoteClientCardView, patch_remote_client_card, remote_client_card_from_view,
};
use super::{
    CachedClientsData, CachedCommercialAccess, CachedDiscoveryCandidates, CachedPendingActionLocks,
    OpenAddDeviceDialog, apply_discovery_candidate_change,
};

#[cfg(any(test, target_os = "android", target_os = "ios"))]
mod scan_ui;
#[cfg(any(target_os = "android", target_os = "ios"))]
use scan_ui::on_scan_requested;
#[cfg(test)]
pub(in crate::ui::view::settings) use scan_ui::submit_scan_fixture;

#[derive(Component)]
struct FindDeviceDialog {
    slots: ds::DialogShell,
    status: Entity,
    closed: bool,
    onboarding: bool,
    found: Option<FoundDevice>,
    card: Option<Entity>,
    refresh_card: bool,
    candidates: Vec<DiscoveryCandidateInfo>,
    clients: Option<crate::ui::ui_event::ClientSnapshot>,
}

#[derive(Component)]
pub(super) struct PairingFromLookup;

#[cfg(any(target_os = "android", target_os = "ios"))]
#[derive(Component)]
struct FindDeviceSubmit;

pub(in crate::ui::view::settings) fn install_find_device_dialog(app: &mut App) {
    app.add_observer(on_open_add_device_dialog)
        .add_observer(on_find_device_candidates_changed)
        .add_observer(on_find_device_relationships_refreshed)
        .add_systems(Update, sync_find_device_card);
}

fn on_open_add_device_dialog(
    ev: On<OpenAddDeviceDialog>,
    mut commands: Commands,
    icons: Res<ResSvgIcons>,
    i18n: Res<I18n>,
    popup_layers: Query<Entity, With<PopupLayer>>,
    existing: Query<&FindDeviceDialog>,
    mut focus: ResMut<InputFocus>,
) {
    let Ok(popup_layer) = popup_layers.single() else { return };
    if existing.iter().any(|dialog| !dialog.closed) {
        return;
    }
    if let Some(opener) = ev.opener {
        // The shared dialog registration captures focus for the return path.
        focus.set(opener, FocusCause::Pressed);
    }
    let (root, _, slots) = ui_widget::spawn_dialog_slots(&mut commands, popup_layer, 420.0);
    commands.entity(slots.header).insert(ds::dialog_heading(
        i18n.t("pairing-add-device"),
        i18n.t("close"),
        icons.icons.x(),
    ));
    commands.spawn((
        ChildOf(slots.footer),
        Node {
            margin: UiRect::right(Val::Auto),
            ..default()
        },
        children![(
            ds::labelled_button(i18n.t("cancel"), ds::ButtonKind::Secondary, None),
            observe(request_find_dialog_close),
        )],
    ));
    let submit = commands
        .spawn((
            ChildOf(slots.footer),
            ds::labelled_button(i18n.t("find-device-action"), ds::ButtonKind::Primary, None),
            observe(on_submit_find_device),
        ))
        .id();
    #[cfg(any(target_os = "android", target_os = "ios"))]
    commands.entity(submit).insert(FindDeviceSubmit);

    #[cfg(any(target_os = "android", target_os = "ios"))]
    let scan = {
        let (button, hovered, tab, mut classes) = ds::button_root(ds::ButtonKind::Secondary);
        classes.add("network-scan-entry");
        commands
            .spawn((
                ChildOf(slots.body),
                button,
                hovered,
                tab,
                classes,
                Node::default(),
                observe(on_scan_requested),
                children![
                    ds::button_icon(icons.icons.scan_line()),
                    (
                        Node {
                            flex_direction: FlexDirection::Column,
                            flex_grow: 1.0,
                            min_width: Val::ZERO,
                            ..default()
                        },
                        children![
                            (
                                Text::new(i18n.t("pairing-scan")),
                                ui_widget::ui_text_font(14.0),
                                Pickable::IGNORE
                            ),
                            (
                                Text::new(i18n.t("pairing-scan-entry-hint")),
                                ui_widget::ui_text_font(13.0),
                                ThemeTextColor(tokens::TEXT_MUTED),
                                Pickable::IGNORE
                            ),
                        ],
                    ),
                    ds::button_icon(icons.icons.chevron_right()),
                ],
            ))
            .id()
    };

    commands.spawn((
        ChildOf(slots.body),
        ui_widget::dialog_field(
            &i18n.t("pairing-target-label"),
            (
                ui_widget::dialog_input(ui_widget::TextInputProps {
                    placeholder: i18n.t("pairing-target-placeholder"),
                    ..crate::ui::widget::user_text_input::direct_address()
                }),
                observe(on_find_device_input_edited),
                observe(submit_form_on_enter(submit)),
            ),
        ),
    ));
    commands.spawn((
        ChildOf(slots.body),
        Text::new(i18n.t("pairing-address-help")),
        ui_widget::ui_text_font(13.0),
        ThemeTextColor(tokens::TEXT_SECONDARY),
    ));
    let status = commands
        .spawn((
            ChildOf(slots.body),
            Node {
                flex_direction: FlexDirection::Column,
                ..default()
            },
        ))
        .id();
    commands
        .entity(root)
        .insert((
            ui_widget::ManagedDialogClose,
            PairingDraft::default(),
            FindDeviceDialog {
                slots,
                status,
                closed: false,
                onboarding: ev.onboarding,
                found: None,
                card: None,
                refresh_card: false,
                candidates: Vec::new(),
                clients: None,
            },
        ))
        .observe(on_close_find_device);
    #[cfg(any(target_os = "android", target_os = "ios"))]
    if ev.scan_immediately {
        commands.trigger(Activate { entity: scan });
    }
}

fn request_find_dialog_close(ev: On<Activate>, mut commands: Commands) {
    commands.trigger(ui_widget::RequestDialogClose { entity: ev.entity });
}

fn on_close_find_device(
    ev: On<ui_widget::RequestDialogClose>,
    mut dialogs: Query<(&mut FindDeviceDialog, &mut PairingDraft)>,
    mut commands: Commands,
) {
    let root = ev.entity;
    let Ok((mut dialog, mut draft)) = dialogs.get_mut(root) else {
        return;
    };
    if dialog.closed {
        return;
    }
    dialog.closed = true;
    if let Some(operation_id) = draft.operation_id.take() {
        commands.trigger(AsyncTask::spawn(async move |ivk| {
            ivk.cancel_find_device(CancelFindDeviceInvoke { operation_id }).await?;
            Ok(CommandQueue::default())
        }));
    }
    commands.entity(root).insert(Visibility::Hidden);
    #[cfg(any(test, target_os = "android", target_os = "ios"))]
    commands.entity(root).remove::<scan_ui::ScanLifetime>();
    commands.trigger(DeferredTask::next(move |commands| {
        commands.entity(root).try_despawn();
    }));
}

fn on_find_device_input_edited(
    ev: On<TextEditChange>,
    form: DialogForm,
    edited: Query<&EditableText>,
    dialogs: Query<&FindDeviceDialog>,
    mut drafts: Query<&mut PairingDraft>,
    mut commands: Commands,
) {
    let input = ev.event_target();
    let Some(root) = form.overlay(input) else { return };
    let (Ok(dialog), Ok(mut draft), Ok(text)) = (dialogs.get(root), drafts.get_mut(root), edited.get(input)) else {
        return;
    };
    if draft.edit_address(&text.value().to_string()) {
        commands.entity(dialog.status).despawn_children();
    }
}

fn on_submit_find_device(
    ev: On<Activate>,
    form: DialogForm,
    mut drafts: Query<&mut PairingDraft>,
    dialogs: Query<&FindDeviceDialog>,
    i18n: Res<I18n>,
    mut commands: Commands,
) {
    let button = ev.entity;
    let (Some(value), Some(root)) = (form.text(button), form.overlay(button)) else {
        return;
    };
    let (Ok(dialog), Ok(mut draft)) = (dialogs.get(root), drafts.get_mut(root)) else {
        return;
    };
    if dialog.closed || dialog.found.is_some() {
        return;
    }
    let request = match draft.begin_submit(value) {
        Ok(Some(request)) => request,
        Ok(None) => return,
        Err(_) => {
            show_find_error(&mut commands, dialog.status, i18n.t("find-device-invalid"));
            return;
        }
    };
    show_connecting_status(&mut commands, dialog.status, "find-device-searching");
    commands.entity(button).insert(InteractionDisabled);
    commands.trigger(find_device_task(root, button, request));
}

fn find_device_task(root: Entity, button: Entity, request: FindDeviceInvoke) -> AsyncTask {
    AsyncTask::spawn(async move |ivk| {
        let operation_id = request.operation_id;
        let result = ivk.find_device(request).await;
        let mut queue = CommandQueue::default();
        queue.push(move |world: &mut World| {
            apply_find_device_result(world, root, button, operation_id, result);
        });
        Ok(queue)
    })
}

fn apply_find_device_result(
    world: &mut World,
    root: Entity,
    button: Entity,
    operation_id: Uuid,
    result: anyhow::Result<FindDeviceReturn>,
) {
    let Some(mut draft) = world.get_mut::<PairingDraft>(root) else {
        return;
    };
    if draft.operation_id != Some(operation_id) {
        return;
    }
    draft.operation_id = None;
    let Some(dialog) = world.get::<FindDeviceDialog>(root) else {
        return;
    };
    let status = dialog.status;
    let slots = dialog.slots.clone();
    let key = match result {
        Ok(Ok(found)) => {
            if let Some(mut dialog) = world.get_mut::<FindDeviceDialog>(root) {
                dialog.found = Some(found);
                dialog.refresh_card = true;
            }
            world.entity_mut(slots.body).despawn_children();
            world.entity_mut(slots.footer).despawn_children();
            let done = world.resource::<I18n>().t("done");
            let done = world
                .spawn((
                    ChildOf(slots.footer),
                    ds::labelled_button(done, ds::ButtonKind::Secondary, None),
                    observe(request_find_dialog_close),
                ))
                .id();
            refresh_find_device_card(world, root);
            if world.resource::<ds::OpenOverlays>().top() == Some(root) {
                world.resource_mut::<InputFocus>().set(done, FocusCause::Navigated);
            }
            return;
        }
        Ok(Err(FindDeviceFailure::InvalidTarget)) => "find-device-invalid",
        Ok(Err(FindDeviceFailure::LocalDevice)) => "find-device-local",
        Ok(Err(FindDeviceFailure::NetworkUnavailable)) => "find-device-network-unavailable",
        Ok(Err(FindDeviceFailure::NotFound)) => "find-device-not-found",
        Ok(Err(FindDeviceFailure::Cancelled)) => "find-device-cancelled",
        Err(_) => "find-device-error",
    };
    if let Ok(mut button) = world.get_entity_mut(button) {
        button.remove::<InteractionDisabled>();
    }
    let message = world.resource::<I18n>().t(key);
    show_result_status(world, status, StatusKind::Error, &message, "", "");
}

fn on_find_device_candidates_changed(
    event: On<DiscoveryCandidatesChanged>,
    mut dialogs: Query<(&mut FindDeviceDialog, &PairingDraft)>,
) {
    for (mut dialog, draft) in &mut dialogs {
        if dialog.closed || (dialog.found.is_none() && draft.operation_id.is_none()) {
            continue;
        }
        if let Some(found) = dialog.found.as_ref() {
            let endpoint = found_endpoint(found);
            let changed = event
                .0
                .upserted
                .as_ref()
                .is_some_and(|candidate| candidate.endpoint_id == endpoint)
                || event.0.removed_endpoint_ids.iter().any(|removed| removed == endpoint);
            if !changed {
                continue;
            }
        }
        apply_discovery_candidate_change(&mut dialog.candidates, event.0.clone());
        dialog.refresh_card = true;
    }
}

fn on_find_device_relationships_refreshed(
    event: On<NetworkRelationshipsRefreshed>,
    mut dialogs: Query<(&mut FindDeviceDialog, &PairingDraft)>,
) {
    if !event.read.is_current() {
        return;
    }
    for (mut dialog, draft) in &mut dialogs {
        if dialog.closed || (dialog.found.is_none() && draft.operation_id.is_none()) {
            continue;
        }
        dialog.clients = Some(event.clients.clone());
        dialog.refresh_card = true;
    }
}

fn sync_find_device_card(
    overlays: Res<ds::OpenOverlays>,
    dialogs: Query<&FindDeviceDialog>,
    changed: Query<
        (),
        Or<(
            Changed<CachedClientsData>,
            Changed<CachedDiscoveryCandidates>,
            Changed<CachedPendingActionLocks>,
            Changed<CachedCommercialAccess>,
        )>,
    >,
    commercial: Option<Res<CommercialAuthorizationUiState>>,
    network: Option<Res<NetworkStatusResource>>,
    mut commands: Commands,
) {
    let Some(root) = overlays.top() else { return };
    let Ok(dialog) = dialogs.get(root) else { return };
    if dialog.found.is_some()
        && (dialog.refresh_card
            || overlays.is_changed()
            || !changed.is_empty()
            || commercial.is_some_and(|state| state.is_changed())
            || network.is_some_and(|state| state.is_changed()))
    {
        commands.queue(move |world: &mut World| {
            if world.resource::<ds::OpenOverlays>().top() == Some(root) {
                refresh_find_device_card(world, root);
            }
        });
    }
}

fn found_endpoint(found: &FoundDevice) -> &str {
    match found {
        FoundDevice::Candidate(candidate) => &candidate.endpoint_id,
        FoundDevice::Peer(client) => &client.endpoint_id,
    }
}

fn refresh_find_device_card(world: &mut World, root: Entity) {
    let mut caches = world.query::<(
        &CachedClientsData,
        &CachedDiscoveryCandidates,
        &CachedCommercialAccess,
        &CachedPendingActionLocks,
    )>();
    let Some(dialog) = world.get::<FindDeviceDialog>(root) else {
        return;
    };
    let Some(found) = dialog.found.as_ref() else { return };
    if dialog.closed {
        return;
    }
    let body = dialog.slots.body;
    let footer = dialog.slots.footer;
    let card = dialog.card;
    let onboarding = dialog.onboarding;
    let endpoint = found_endpoint(found).to_owned();
    let cached = caches.single(world).ok();
    let client = cached
        .and_then(|(clients, ..)| clients.0.iter().find(|client| client.endpoint_id == endpoint))
        .or_else(|| {
            dialog
                .clients
                .as_ref()?
                .iter()
                .find(|client| client.endpoint_id == endpoint)
        });
    let candidate = cached
        .and_then(|(_, candidates, ..)| candidates.0.iter().find(|candidate| candidate.endpoint_id == endpoint))
        .or_else(|| {
            dialog
                .candidates
                .iter()
                .find(|candidate| candidate.endpoint_id == endpoint)
        });
    let commercial_access = world
        .get_resource::<CommercialAuthorizationUiState>()
        .and_then(CommercialAuthorizationUiState::access)
        .or_else(|| cached.map(|(_, _, access, _)| access.0))
        .unwrap_or(CommercialAccessView::LocalOnly);
    let locked = cached.is_some_and(|(_, _, _, locks)| locks.0.locks_endpoint(&endpoint));
    let pairing_request = cached
        .and_then(|(_, _, _, locks)| locks.0.pairing(&endpoint))
        .map(|card| card.session.request_id);
    let peer_source = |client: &DiscoveredClientInfo| RemoteClientCardSource::Peer {
        relation_kind: client
            .relationship_view
            .facts
            .kinds
            .first()
            .copied()
            .unwrap_or(PeerRelationViewKind::Unknown),
        client: client.clone(),
    };
    let candidate_source = |candidate: &DiscoveryCandidateInfo| RemoteClientCardSource::Candidate {
        candidate: candidate.clone(),
        commercial_access,
    };
    let source = match (client, candidate, found) {
        (Some(client), _, _) => peer_source(client),
        (None, Some(candidate), FoundDevice::Peer(_)) if dialog.clients.is_some() => candidate_source(candidate),
        (None, _, FoundDevice::Peer(client)) => peer_source(client),
        (None, candidate, FoundDevice::Candidate(receipt)) => candidate_source(candidate.unwrap_or(receipt)),
    };
    // Keep the lookup usable if qualification fails before a request exists.
    // Once the authoritative row is visible, it takes over this interaction.
    if let Some(request_id) = pairing_request
        && world.get::<PairingFromLookup>(root).is_some()
        && let Some(target) = super::pending_request::pairing_focus_target(world, request_id)
    {
        world.resource_mut::<InputFocus>().set(target, FocusCause::Navigated);
        world.trigger(ui_widget::RequestDialogClose { entity: root });
        return;
    }
    let i18n = world.resource::<I18n>().clone();
    let view = RemoteClientCardView::new(source, locked, super::network_running_from_world(world), &i18n)
        .with_pairing(pairing_request.is_some())
        .with_activation_only(onboarding && commercial_access != CommercialAccessView::Active);
    let icons = world.resource::<ResSvgIcons>().icons.clone();
    let card = if let Some(card) = card {
        let focus_fallback = world
            .get::<Children>(footer)
            .and_then(|children| children.iter().next())
            .unwrap_or(root);
        patch_remote_client_card(world, card, view, &icons, &i18n, focus_fallback);
        card
    } else {
        world.spawn((
            ChildOf(body),
            crate::ui::assisted_activation::result_notice(endpoint, &i18n, &icons),
        ));
        world
            .spawn((ChildOf(body), remote_client_card_from_view(view, icons, i18n)))
            .id()
    };
    if let Some(mut dialog) = world.get_mut::<FindDeviceDialog>(root) {
        dialog.card = Some(card);
        dialog.refresh_card = false;
    }
}

pub(super) fn find_result_card_dialog(world: &World, root: Entity) -> bool {
    world
        .get::<FindDeviceDialog>(root)
        .is_some_and(|dialog| !dialog.closed && dialog.card.is_some())
}

fn show_find_error(commands: &mut Commands, status: Entity, message: String) {
    commands.queue(move |world: &mut World| {
        show_result_status(world, status, StatusKind::Error, &message, "", "");
    });
}
