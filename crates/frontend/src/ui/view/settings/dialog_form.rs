//! Locate the fields and receipt target of the settings dialog being submitted.
use bevy::{ecs::system::SystemParam, prelude::*, ui::InteractionDisabled};
use ui_widget::{DialogOverlay, RequestDialogClose, TextInputValue};

#[derive(SystemParam)]
pub(in crate::ui::view) struct DialogForm<'w, 's> {
    parents: Query<'w, 's, &'static ChildOf>,
    children: Query<'w, 's, &'static Children>,
    overlays: Query<'w, 's, (), With<DialogOverlay>>,
    inputs: Query<'w, 's, &'static TextInputValue>,
}

impl DialogForm<'_, '_> {
    pub(super) fn field(&self, button: Entity, matches: impl FnMut(&Entity) -> bool) -> Option<Entity> {
        let overlay = self.overlay(button)?;
        self.children.iter_descendants(overlay).find(matches)
    }

    pub(super) fn overlay(&self, control: Entity) -> Option<Entity> {
        self.parents
            .iter_ancestors(control)
            .find(|entity| self.overlays.contains(*entity))
    }

    pub(in crate::ui::view) fn text(&self, button: Entity) -> Option<&str> {
        let entity = self.field(button, |entity| self.inputs.contains(*entity))?;
        Some(self.inputs.get(entity).ok()?.0.as_str())
    }
}

pub(in crate::ui::view) fn finish_submit(world: &mut World, button: Entity, error: Option<&str>) {
    let Ok(mut submit) = world.get_entity_mut(button) else {
        return;
    };
    if let Some(key) = error {
        submit.remove::<InteractionDisabled>();
        world.trigger(crate::ui::ui_event::WarningEvent {
            i18n_key: key.into(),
            args: Default::default(),
        });
    } else {
        world.trigger(RequestDialogClose { entity: button });
    }
}

#[cfg(test)]
mod tests {
    use super::super::network;
    use super::*;
    use crate::{
        invoke_sender::InvokeSender,
        plugin::{
            AsyncTask,
            svg_icon::{Icons, ResSvgIcons},
        },
    };
    use bevy::{
        input::{
            ButtonState,
            keyboard::{Key, KeyboardInput},
        },
        input_focus::{FocusCause, FocusedInput, InputFocus},
        ui_widgets::{Activate, Button},
    };
    use bevy_resvg::vector::asset::SvgAsset;
    use lianyin_share::structs::{
        commercial_authorization::{
            CommercialAccessView, CommercialAuthorizationView, CommercialPrimaryAction, CommercialSessionView,
            CommercialTierView, DiscoveryCandidateInfo,
        },
        emit::DiscoveryCandidatesChangedMsg,
        identity::DeviceType,
        invoke::{
            FindDeviceFailure, FindDeviceTarget, FoundDevice, InitiatePairingReturn, Ivk, PairingComparisonView,
            PairingSessionRef, PairingStatus, PendingCounterpartyDisplay, PendingRequestInfo, PendingRequestKind,
        },
    };
    use ui_widget::design_system::OpenOverlays;

    #[derive(Resource, Default)]
    struct Tasks(Vec<AsyncTask>);

    fn app_with_network_dialogs() -> App {
        let mut app = App::new();
        app.add_plugins((
            MinimalPlugins,
            AssetPlugin::default(),
            bevy::scene::ScenePlugin,
            ui_widget::DialogPlugin,
            ui_widget::design_system::OverlayPlugin,
        ));
        app.init_resource::<Assets<Image>>()
            .init_asset::<SvgAsset>()
            .init_resource::<Tasks>()
            .init_resource::<InputFocus>();
        let server = app.world().resource::<AssetServer>().clone();
        app.insert_resource(ResSvgIcons {
            icons: Icons::new(server),
        })
        .insert_resource(crate::i18n::build_i18n("en"))
        .add_observer(network::on_open_remote_rename_dialog)
        .add_observer(network::on_open_rename_dialog)
        .add_observer(network::on_open_add_direct_dialog)
        .add_observer(network::on_open_listen_port_dialog)
        .add_observer(|mut ev: On<AsyncTask>, mut tasks: ResMut<Tasks>| tasks.0.push(AsyncTask(ev.0.take())));
        app.world_mut().spawn((crate::ui::popup::PopupLayer, Node::default()));
        network::install_find_device_dialog(&mut app);
        network::install_pairing_feedback(&mut app);
        app
    }

    fn button_in(world: &mut World, root: Entity, label_key: &str) -> Entity {
        let label = world.resource::<crate::i18n::I18n>().t(label_key);
        let text = crate::ui::catalog_refresh::descendants(world, root)
            .into_iter()
            .find(|entity| world.get::<Text>(*entity).is_some_and(|text| text.0 == label))
            .expect("localized button label");
        std::iter::successors(Some(text), |entity| world.get::<ChildOf>(*entity).map(ChildOf::parent))
            .find(|entity| world.get::<Button>(*entity).is_some())
            .expect("button ancestor")
    }

    fn take_task(
        world: &mut World,
    ) -> (
        tokio::task::JoinHandle<anyhow::Result<bevy::ecs::world::CommandQueue>>,
        tokio::sync::mpsc::Receiver<Ivk>,
    ) {
        let mut tasks = world.resource_mut::<Tasks>();
        assert_eq!(tasks.0.len(), 1, "exactly one async action");
        let mut task = tasks.0.pop().unwrap();
        let (ivk_tx, rx) = tokio::sync::mpsc::channel(1);
        let run = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx }));
        (run, rx)
    }

    #[tokio::test]
    async fn network_dialog_first_click_submits_its_own_input_and_keeps_other_drafts() {
        let mut app = app_with_network_dialogs();
        app.world_mut()
            .spawn((TextInputValue("hidden search".into()), Visibility::Hidden));
        for (i, input, label_key) in [
            (1, "", "save"),
            (2, "Living room", "save"),
            (3, "127.0.0.1:32001", "button-connect"),
            (7, "32299", "save"),
        ] {
            match i {
                1 => app.world_mut().trigger(network::OpenRemoteRenameDialog {
                    endpoint_id: "peer".into(),
                    original_name: "Peer".into(),
                    current_nickname: "Previous".into(),
                }),
                2 => app.world_mut().trigger(network::OpenRenameDialog),
                3 => app.world_mut().trigger(network::OpenAddDirectDialog),
                7 => app
                    .world_mut()
                    .trigger(network::OpenListenPortDialog { current_port: None }),
                _ => unreachable!(),
            }
            app.world_mut().flush();
            let world = app.world_mut();
            let root = world
                .query_filtered::<Entity, Or<(With<DialogOverlay>, With<ui_widget::design_system::DismissibleModal>)>>()
                .single(world)
                .unwrap();
            let children: Vec<_> = world
                .query::<&Children>()
                .query(world)
                .iter_descendants::<Children>(root)
                .collect();
            let field = children
                .iter()
                .copied()
                .find(|id| world.get::<TextInputValue>(*id).is_some())
                .unwrap();
            if i == 7 {
                assert!(world.get::<TextInputValue>(field).unwrap().0.is_empty());
            }
            world.get_mut::<TextInputValue>(field).unwrap().0 = input.into();
            let button = button_in(world, root, label_key);
            world.trigger(Activate { entity: button });
            world.flush();
            let (run, mut rx) = take_task(world);
            match rx.recv().await.unwrap() {
                Ivk::UpdatePeerNickname(reply, p) => {
                    assert_eq!((p.endpoint_id.as_str(), p.nickname.as_str()), ("peer", input));
                    // A later window is still open when the original save completes.
                    let other = world.spawn(ui_widget::dialog_overlay_bundle()).id();
                    reply.send(Ok(())).unwrap();
                    run.await.unwrap().unwrap().apply(world);
                    world.flush();
                    assert!(world.get_entity(root).is_err());
                    assert!(world.get_entity(other).is_ok());
                    world.despawn(other);
                    continue;
                }
                Ivk::UpdateDisplayName(reply, p) => {
                    assert_eq!(p.display_name, input);
                    reply.send(Err(anyhow::anyhow!("synthetic write failure"))).unwrap();
                }
                Ivk::ConnectDirect(reply, p) => {
                    assert_eq!(p.address, input);
                    reply.send(Err(anyhow::anyhow!("synthetic failure"))).unwrap();
                }
                Ivk::SetNetworkPreferences(reply, update) => {
                    assert_eq!(update.port.unwrap().fixed(), Some(32299));
                    assert!(world.get_entity(root).is_ok(), "pending save keeps the dialog");
                    reply
                        .send(Err(anyhow::anyhow!("synthetic port write failure")))
                        .unwrap();
                }
                _ => panic!("unexpected form submission"),
            }
            run.await.unwrap().unwrap().apply(world);
            world.flush();
            assert_eq!(world.get::<TextInputValue>(field).unwrap().0, input);
            if i == 7 {
                assert!(world.get::<InteractionDisabled>(button).is_none());
                world.trigger(Activate { entity: button });
                world.flush();
                let mut retry = world.resource_mut::<Tasks>().0.pop().unwrap();
                let (ivk_tx, mut rx) = tokio::sync::mpsc::channel(1);
                let request = tokio::spawn(retry.0.take().unwrap()(InvokeSender { ivk_tx }));
                let Ivk::SetNetworkPreferences(reply, update) = rx.recv().await.unwrap() else {
                    panic!("port retry save");
                };
                assert_eq!(update.port.unwrap().fixed(), Some(32299));
                let mut settings = Default::default();
                update.apply(&mut settings);
                reply
                    .send(Ok(lianyin_share::structs::invoke::NetworkServicesSettingsStatus::new(
                        &settings,
                        lianyin_share::structs::lifecycle::NetworkStatus::Disabled,
                        None,
                    )))
                    .unwrap();
                request.await.unwrap().unwrap().apply(world);
                world.flush();
                assert!(world.get_entity(root).is_err());
                continue;
            }
            world.despawn(root);
        }
    }
    const FIND_ENDPOINT: &str = "66cd608b928b88e50e0efeaa33faf1c43cefe07294b0b87e9fe0aba6a3cf7633";

    fn open_find_form(world: &mut World, opener: Entity, onboarding: bool) -> (Entity, Entity, Entity) {
        world.trigger(network::OpenAddDeviceDialog {
            opener: Some(opener),
            onboarding,
            ..default()
        });
        world.flush();
        let root = world.resource::<OpenOverlays>().top().unwrap();
        let input = crate::ui::catalog_refresh::descendants(world, root)
            .into_iter()
            .find(|entity| world.get::<TextInputValue>(*entity).is_some())
            .expect("device search input");
        let button = button_in(world, root, "find-device-action");
        (root, input, button)
    }

    fn send_enter(world: &mut World, input: Entity, repeat: bool) {
        let window = Entity::PLACEHOLDER;
        world.trigger(FocusedInput::new(
            input,
            KeyboardInput {
                key_code: KeyCode::NumpadEnter,
                logical_key: Key::Enter,
                state: ButtonState::Pressed,
                text: None,
                repeat,
                window,
            },
            window,
        ));
    }

    #[tokio::test]
    async fn network_dialog_find_device_click_enter_and_scan_render_the_same_live_card() {
        let mut app = app_with_network_dialogs();
        app.init_resource::<super::super::CommercialAuthorizationUiState>();
        let activated = CommercialAuthorizationView {
            session: CommercialSessionView::SignedIn,
            access: CommercialAccessView::Active,
            tier: CommercialTierView::Founder,
            trial_expires_at: None,
            current_device_enabled: true,
            device_quota: None,
            online_required_for_account_actions: true,
            has_local_account_scope: true,
            primary_action: CommercialPrimaryAction::None,
        };
        let opener = app.world_mut().spawn(Button).id();
        for entry in ["click", "enter", "scan"] {
            let onboarding = entry == "scan";
            let world = app.world_mut();
            let mut access = activated.clone();
            if onboarding {
                access.access = CommercialAccessView::LocalOnly;
                access.current_device_enabled = false;
            }
            world
                .resource_mut::<super::super::CommercialAuthorizationUiState>()
                .apply_emit(access);
            let (root, input, find) = open_find_form(world, opener, onboarding);
            let receipt = DiscoveryCandidateInfo {
                endpoint_id: FIND_ENDPOINT.into(),
                display_name: "Receipt device".into(),
                device_type: Some(DeviceType::Desktop),
                is_reachable: true,
                last_seen_ts: 0,
            };
            let publish_name = |world: &mut World| {
                world.trigger(crate::ui::ui_event::DiscoveryCandidatesChanged(
                    DiscoveryCandidatesChangedMsg {
                        upserted: Some(DiscoveryCandidateInfo {
                            display_name: "Studio speaker".into(),
                            ..receipt.clone()
                        }),
                        removed_endpoint_ids: Vec::new(),
                    },
                ));
            };
            world.get_mut::<TextInputValue>(input).unwrap().0 = match entry {
                "click" => FIND_ENDPOINT.into(),
                "enter" => "speaker.local:12121".into(),
                _ => "old value".into(),
            };
            match entry {
                "click" => {
                    world.trigger(Activate { entity: find });
                    world.trigger(Activate { entity: find });
                    publish_name(world);
                }
                "enter" => {
                    world.resource_mut::<InputFocus>().set(input, FocusCause::Navigated);
                    send_enter(world, input, true);
                    world.flush();
                    assert!(world.resource::<Tasks>().0.is_empty());
                    send_enter(world, input, false);
                }
                _ => network::submit_scan_fixture(
                    world,
                    root,
                    input,
                    find,
                    format!("LIANYIN-PAIR-1:{FIND_ENDPOINT}@192.0.2.8:12121"),
                ),
            }
            world.flush();
            let (run, mut rx) = take_task(world);
            let Ivk::FindDevice(reply, request) = rx.recv().await.unwrap() else {
                panic!("search starts with FindDevice");
            };
            match (entry, request.target) {
                (
                    "click",
                    FindDeviceTarget::Endpoint {
                        endpoint_id,
                        direct_address,
                    },
                ) => {
                    assert_eq!(endpoint_id, FIND_ENDPOINT);
                    assert_eq!(direct_address, None);
                }
                ("enter", FindDeviceTarget::Address(address)) => assert_eq!(address, "speaker.local:12121"),
                (
                    "scan",
                    FindDeviceTarget::Endpoint {
                        endpoint_id,
                        direct_address,
                    },
                ) => {
                    assert_eq!(endpoint_id, FIND_ENDPOINT);
                    assert_eq!(direct_address, Some("192.0.2.8:12121".parse().unwrap()));
                    assert_eq!(world.get::<TextInputValue>(input).unwrap().0, "192.0.2.8:12121");
                }
                _ => panic!("unexpected search target"),
            }
            reply.send(Ok(Ok(FoundDevice::Candidate(receipt.clone())))).unwrap();
            run.await.unwrap().unwrap().apply(world);
            if entry != "click" {
                publish_name(world);
            }
            app.update();
            let world = app.world_mut();
            assert!(world.get_entity(input).is_err());
            let done = button_in(world, root, "done");
            assert_eq!(world.resource::<InputFocus>().get(), Some(done));
            let descendants = crate::ui::catalog_refresh::descendants(world, root);
            assert!(descendants.iter().any(|entity| {
                world
                    .get::<Text>(*entity)
                    .is_some_and(|text| text.0 == "Studio speaker")
            }));
            assert!(
                world.resource::<Tasks>().0.is_empty(),
                "finding a device does not bind it"
            );
            if onboarding {
                button_in(world, root, "settings-assisted-request");
                let bind_label = world.resource::<crate::i18n::I18n>().t("button-bind");
                assert!(
                    descendants
                        .iter()
                        .all(|entity| world.get::<Text>(*entity).is_none_or(|text| text.0 != bind_label))
                );
                world
                    .resource_mut::<super::super::CommercialAuthorizationUiState>()
                    .apply_emit(activated.clone());
                app.update();
                assert_eq!(app.world().resource::<OpenOverlays>().top(), Some(root));
            }
            let world = app.world_mut();
            let bind = button_in(world, root, "button-bind");
            world.trigger(ui_widget::TapActivate { entity: bind });
            world.flush();
            let (run, mut rx) = take_task(world);
            let Ivk::InitiatePairing(reply, request) = rx.recv().await.unwrap() else {
                panic!("card action starts pairing");
            };
            assert_eq!(request.target_endpoint_id, FIND_ENDPOINT);
            assert!(request.operation_id.is_some());
            let session = PairingSessionRef {
                request_id: uuid::Uuid::new_v4(),
                pairing_session_id: uuid::Uuid::new_v4(),
            };
            reply
                .send(Ok(InitiatePairingReturn::ConvergedAsResponder { session }))
                .unwrap();
            run.await.unwrap().unwrap().apply(world);
            let pairing_snapshot = |status, locally_confirmed| {
                vec![PendingRequestInfo {
                    request_id: session.request_id,
                    endpoint_id: FIND_ENDPOINT.into(),
                    counterparty_display: PendingCounterpartyDisplay::Resolved {
                        display_name: "Authenticated Peer".into(),
                        device_type: lianyin_share::structs::identity::DeviceType::HeadlessService,
                    },
                    message: None,
                    elapsed_secs: 0,
                    kind: PendingRequestKind::PairingResponder {
                        pairing_session_id: session.pairing_session_id,
                        comparison: PairingComparisonView {
                            code: Some("024164".into()),
                            status,
                            locally_confirmed,
                        },
                    },
                }]
            };
            let icons = world.resource::<ResSvgIcons>().icons.clone();
            let i18n = world.resource::<crate::i18n::I18n>().clone();
            let pending = world
                .spawn(network::onboarding_remote_clients_region(
                    Vec::new(),
                    Vec::new(),
                    CommercialAccessView::Active,
                    network::DeviceListState {
                        active_tab: 3,
                        pending: Some(pairing_snapshot(PairingStatus::CompareCodes, false)),
                    },
                    true,
                    icons.clone(),
                    i18n.clone(),
                ))
                .id();
            app.update();
            let world = app.world_mut();
            assert_eq!(world.get::<Visibility>(root), Some(&Visibility::Hidden));
            let descendants = crate::ui::catalog_refresh::descendants(world, pending);
            assert!(!descendants.iter().any(|entity| {
                world
                    .get::<Text>(*entity)
                    .is_some_and(|text| text.contains(&FIND_ENDPOINT[..16]))
            }));
            for expected in [
                "024 164",
                "Authenticated Peer",
                "Compare the pairing code on both devices",
            ] {
                assert!(
                    descendants
                        .iter()
                        .any(|entity| { world.get::<Text>(*entity).is_some_and(|text| text.contains(expected)) }),
                    "comparison must show {expected} in Pending Requests"
                );
            }
            let focus = world.resource::<InputFocus>().get().expect("pending comparison focus");
            assert!(descendants.contains(&focus));
            assert!(
                world.resource::<Tasks>().0.is_empty(),
                "loading a comparison does not approve it"
            );
            let confirm = button_in(world, pending, "pairing-comparison-confirm");
            world.trigger(ui_widget::TapActivate { entity: confirm });
            world.flush();
            let (run, mut rx) = take_task(world);
            let Ivk::ConfirmPairing(reply, args) = rx.recv().await.unwrap() else {
                panic!("user must confirm the comparison")
            };
            assert_eq!(args.endpoint_id, FIND_ENDPOINT);
            assert_eq!(args.session, session);
            reply.send(Ok(())).unwrap();
            run.await.unwrap().unwrap().apply(world);
            network::apply_onboarding_pending_request_snapshot(
                world,
                Some(pairing_snapshot(PairingStatus::WaitingForPeer, true)),
                icons,
                i18n,
            );
            app.update();
            let world = app.world_mut();
            let waiting = world
                .resource::<crate::i18n::I18n>()
                .t("pairing-comparison-waiting-for-peer");
            assert!(
                crate::ui::catalog_refresh::descendants(world, pending)
                    .iter()
                    .any(|entity| { world.get::<Text>(*entity).is_some_and(|text| text.0 == waiting) })
            );
            assert!(
                world.resource::<Tasks>().0.is_empty(),
                "handoff does not send cancellation"
            );
            world.despawn(root);
            world.despawn(pending);
        }
    }

    #[tokio::test]
    async fn network_dialog_find_device_failure_retries_and_close_cancel_ignores_old_reply() {
        let mut app = app_with_network_dialogs();
        let world = app.world_mut();
        let opener = world.spawn(Button).id();
        let (root, input, find) = open_find_form(world, opener, false);
        world.get_mut::<TextInputValue>(input).unwrap().0 = "192.0.2.8:42001".into();
        world.trigger(Activate { entity: find });
        world.flush();
        let (run, mut rx) = take_task(world);
        let Ivk::FindDevice(reply, first) = rx.recv().await.unwrap() else {
            panic!("find request")
        };
        reply.send(Ok(Err(FindDeviceFailure::NotFound))).unwrap();
        run.await.unwrap().unwrap().apply(world);
        assert_eq!(world.get::<TextInputValue>(input).unwrap().0, "192.0.2.8:42001");
        assert!(world.get::<InteractionDisabled>(find).is_none());

        world.trigger(Activate { entity: find });
        world.flush();
        let (run, mut rx) = take_task(world);
        let Ivk::FindDevice(reply, second) = rx.recv().await.unwrap() else {
            panic!("find retry")
        };
        assert_ne!(first.operation_id, second.operation_id);
        let cancel = button_in(world, root, "cancel");
        world.trigger(Activate { entity: cancel });
        world.flush();
        let (cancel_run, mut cancel_rx) = take_task(world);
        let Ivk::CancelFindDevice(cancel_reply, request) = cancel_rx.recv().await.unwrap() else {
            panic!("cancel request")
        };
        assert_eq!(request.operation_id, second.operation_id);
        cancel_reply.send(Ok(())).unwrap();
        let (current_root, current_input, _) = open_find_form(world, opener, false);
        assert_ne!(root, current_root);
        reply
            .send(Ok(Ok(FoundDevice::Candidate(DiscoveryCandidateInfo {
                endpoint_id: FIND_ENDPOINT.into(),
                display_name: "Late candidate".into(),
                device_type: None,
                is_reachable: true,
                last_seen_ts: 0,
            }))))
            .unwrap();
        run.await.unwrap().unwrap().apply(world);
        cancel_run.await.unwrap().unwrap().apply(world);
        assert!(
            world.get_entity(input).is_ok(),
            "hidden form does not accept its late success"
        );
        assert_eq!(world.get::<TextInputValue>(current_input).unwrap().0, "");
    }
}
