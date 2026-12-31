//! Real Bevy observers -> Invoke -> returned command queue. No second UI model.
use super::device_policy::load_device_policy;
use super::*;
use crate::invoke_sender::InvokeSender;

#[derive(Resource, Default)]
struct Tasks(Vec<AsyncTask>);
#[derive(Resource, Default)]
struct Progress(Vec<ZoneJoinRequest>);
#[derive(Resource, Default)]
struct Warnings(Vec<String>);
#[derive(Resource, Default)]
struct JoinUpdates(Vec<ZoneJoinRequest>);
#[derive(Resource, Default)]
struct UsageTargets(Vec<ZoneTarget>);

pub(super) fn app() -> App {
    let mut app = App::new();
    // The actual audio glyph scene uses Bevy's ScenePatch infrastructure.
    app.add_plugins((
        TaskPoolPlugin::default(),
        bevy::asset::AssetPlugin::default(),
        bevy::scene::ScenePlugin,
    ));
    app.insert_resource(crate::i18n::build_i18n("en"));
    app.init_resource::<Tasks>()
        .init_resource::<Progress>()
        .init_resource::<Warnings>()
        .init_resource::<JoinUpdates>()
        .init_resource::<ZoneClientUiState>();
    app.add_observer(|mut ev: On<AsyncTask>, mut tasks: ResMut<Tasks>| tasks.0.push(AsyncTask(ev.0.take())));
    app.add_observer(|ev: On<OpenZoneJoinProgress>, mut progress: ResMut<Progress>| {
        progress.0.push(ev.request.clone())
    });
    app.add_observer(member_action);
    app.add_observer(
        |ev: On<crate::ui::ui_event::ZoneJoinProgressChanged>, mut updates: ResMut<JoinUpdates>| {
            updates.0.push(ev.request.clone());
        },
    );
    app.add_observer(
        |ev: On<crate::ui::ui_event::WarningEvent>, mut warnings: ResMut<Warnings>| {
            warnings.0.push(ev.i18n_key.clone());
        },
    );
    app
}

pub(super) fn request() -> ZoneJoinRequest {
    ZoneJoinRequest {
        invitation: false,
        initial_capabilities: Default::default(),
        output_result: None,
        request_id: Uuid::new_v4(),
        target: ZoneTarget {
            zone_id: "shared".into(),
            host_endpoint_id: "f2d1b507a87f1c15b561652df30d35ef6624dcfd0854bab9f2c2977aadf108d0"
                .parse()
                .unwrap(),
        },
        zone_name: "Living room".into(),
        client_endpoint_id: "0101010101010101010101010101010101010101010101010101010101010101"
            .parse()
            .unwrap(),
        output: None,
        host_consented: false,
        client_consented: true,
        status: ZoneJoinStatus::AwaitingConsent,
    }
}

pub(super) fn button(world: &mut World, label: &str) -> Entity {
    let mut current = world
        .query::<(Entity, &Text)>()
        .iter(world)
        .find(|(_, text)| text.0 == label)
        .unwrap()
        .0;
    loop {
        if world.get::<bevy::ui_widgets::Button>(current).is_some() {
            return current;
        }
        current = world.get::<ChildOf>(current).unwrap().parent();
    }
}

pub(super) fn task(
    app: &mut App,
) -> (
    tokio::task::JoinHandle<anyhow::Result<CommandQueue>>,
    tokio::sync::mpsc::Receiver<Ivk>,
) {
    app.world_mut().flush();
    let mut task = app.world_mut().resource_mut::<Tasks>().0.pop().unwrap();
    let (ivk_tx, rx) = tokio::sync::mpsc::channel(4);
    (tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx })), rx)
}

#[tokio::test]
async fn joined_overview_renders_before_client_names() {
    use crate::plugin::svg_icon::{Icons, ResSvgIcons};
    use bevy_resvg::vector::asset::SvgAsset;

    let mut app = app();
    app.init_asset::<SvgAsset>().add_observer(roster::refresh_section);
    let icons = Icons::new(app.world().resource::<AssetServer>().clone());
    app.insert_resource(ResSvgIcons { icons });
    let overview = app.world_mut().spawn(Node::default()).id();
    let group = app
        .world_mut()
        .spawn((
            Node {
                display: Display::None,
                ..default()
            },
            ChildOf(overview),
        ))
        .id();
    let management = JoinedZoneManagement {
        overview,
        incoming_requests: app.world_mut().spawn_empty().id(),
        progress: app.world_mut().spawn(Node::default()).id(),
    };
    app.world_mut().spawn((Node::default(), ChildOf(group), management));

    app.world_mut().trigger(RefreshZoneClientMembers);
    app.world_mut().flush();
    let (run, mut rx) = task(&mut app);
    let Ivk::GetJoinedZones(reply) = rx.recv().await.unwrap() else {
        panic!()
    };
    reply.send(Err(anyhow::anyhow!("unavailable"))).unwrap();
    run.await.unwrap().unwrap().apply(app.world_mut());
    app.world_mut().flush();
    let label = app.world().resource::<I18n>().t("zone-clients-refresh");
    let retry = button(app.world_mut(), &label);
    assert!(ui_widget::focus::is_displayed(app.world(), retry));
    app.world_mut().trigger(TapActivate { entity: retry });
    app.world_mut().flush();
    let (run, mut rx) = task(&mut app);
    let Ivk::GetJoinedZones(reply) = rx.recv().await.unwrap() else {
        panic!("first obtain the local joined roster");
    };
    reply
        .send(Ok(vec![JoinedZoneTarget {
            target: request().target,
            membership_id: Uuid::new_v4(),
            relationship_epoch: 0,
            name: "Living room".into(),
            status: JoinedZoneStatus::Joined,
        }]))
        .unwrap();
    let mut cq = tokio::select! {
        biased;
        result = run => result.unwrap().unwrap(),
        Some(_) = rx.recv() => panic!("the joined roster must render before any secondary request"),
    };
    cq.apply(app.world_mut());
    app.world_mut().flush();
    assert!(
        app.world_mut()
            .query::<&Text>()
            .iter(app.world())
            .any(|text| text.0 == "Living room")
    );
    assert!(app.world().get_entity(retry).is_err());
    let unavailable = app.world().resource::<I18n>().t("zone-clients-unavailable");
    assert!(
        !app.world_mut()
            .query::<&Text>()
            .iter(app.world())
            .any(|text| text.0.contains(&unavailable)),
        "an unread directory does not establish that the host is unavailable"
    );

    let reopened = app.world_mut().spawn((Node::default(), management)).id();
    app.world_mut().trigger(RefreshZoneClientMembers);
    app.world_mut().flush();
    assert!(
        crate::ui::catalog_refresh::descendants(app.world_mut(), reopened)
            .iter()
            .any(|entity| app
                .world()
                .get::<Text>(*entity)
                .is_some_and(|text| text.0 == "Living room"))
    );
}

#[tokio::test]
async fn leave_closes_only_the_departed_zone_after_local_commit() {
    let mut app = app();
    let target = request().target;
    let membership_id = Uuid::new_v4();
    let mut details = |target| {
        app.world_mut()
            .spawn(ZoneClientDialogBody {
                view: DialogView::Details(target),
                generation: Uuid::new_v4(),
                status: Entity::PLACEHOLDER,
            })
            .observe(|event: On<ui_widget::RequestDialogClose>, mut commands: Commands| {
                commands.entity(event.entity).despawn();
            })
            .id()
    };
    let owner = details(target.clone());
    let other = details(crate::zone_test_support::target("another"));
    for success in [false, true] {
        app.world_mut().trigger(MemberAction {
            target: target.clone(),
            command: MemberCommand::Leave(membership_id),
        });
        let (run, mut rx) = task(&mut app);
        let Ivk::LeaveSharedZone(reply, params) = rx.recv().await.unwrap() else {
            panic!("expected leave");
        };
        assert_eq!(params.target, target);
        assert_eq!(params.membership_id, membership_id);
        reply
            .send(if success {
                Ok(())
            } else {
                Err(anyhow::anyhow!("save failed"))
            })
            .unwrap();
        run.await.unwrap().unwrap().apply(app.world_mut());
        app.world_mut().flush();
        assert_eq!(app.world().get_entity(owner).is_err(), success);
        assert!(app.world().get_entity(other).is_ok());
    }
    assert_eq!(app.world().resource::<Warnings>().0, ["zone-clients-leave-failed"]);
}

#[tokio::test]
async fn zone_shared_membership_request_progress_preserves_identity_and_terminal_feedback() {
    let mut app = app();
    let pending = request();
    let join = app
        .world_mut()
        .spawn(action_button(
            pending.target.clone(),
            MemberCommand::Join { guided: false },
            "Join".into(),
        ))
        .id();
    app.world_mut().trigger(TapActivate { entity: join });
    app.world_mut().trigger(TapActivate { entity: join });
    app.world_mut().flush();
    assert_eq!(app.world().resource::<Tasks>().0.len(), 1);
    let (run, mut rx) = task(&mut app);
    match rx.recv().await.unwrap() {
        Ivk::RequestZoneJoin(reply, params) => {
            assert_eq!(params.target, pending.target);
            reply.send(Ok(pending.clone())).unwrap();
        }
        _ => panic!("joining must not change either client's playback selection"),
    }
    run.await.unwrap().unwrap().apply(app.world_mut());
    app.world_mut().flush();
    assert!(app.world().resource::<Progress>().0.is_empty());
    assert_eq!(app.world().resource::<JoinUpdates>().0.last(), Some(&pending));
    let i18n = app.world().resource::<I18n>().clone();
    let pending_row = pending.clone();
    app.world_mut()
        .spawn(Children::spawn(SpawnWith(move |rows: &mut RelatedSpawner<ChildOf>| {
            request_row(rows, &pending_row, false, &i18n, None)
        })));
    let cancel = button(app.world_mut(), "Cancel request");
    app.world_mut().trigger(TapActivate { entity: cancel });
    let (run, mut rx) = task(&mut app);
    let mut cancelled = pending.clone();
    cancelled.status = ZoneJoinStatus::Aborted {
        reason: ZoneJoinAbortReason::Cancelled,
    };
    match rx.recv().await.unwrap() {
        Ivk::CancelZoneJoin(reply, params) => {
            assert_eq!(params.target, pending.target);
            assert_eq!(params.request_id, pending.request_id);
            reply.send(Ok(cancelled.clone())).unwrap();
        }
        _ => panic!("cancel must reuse the original join identity"),
    }
    run.await.unwrap().unwrap().apply(app.world_mut());
    app.world_mut().flush();
    assert!(app.world().resource::<Progress>().0.is_empty());
    assert_eq!(app.world().resource::<JoinUpdates>().0.last(), Some(&cancelled));

    // An unsupported peer must not be presented as a transient retry failure.
    app.world_mut().trigger(TapActivate { entity: join });
    let (run, mut rx) = task(&mut app);
    match rx.recv().await.unwrap() {
        Ivk::RequestZoneJoin(reply, _) => reply.send(Err(ZoneAccessError::Unsupported.into())).unwrap(),
        _ => panic!("retry must use the shared Zone join entry"),
    }
    run.await.unwrap().unwrap().apply(app.world_mut());
    app.world_mut().flush();
    assert_eq!(
        app.world().resource::<Warnings>().0,
        vec!["zone-clients-upgrade-required"]
    );
    assert!(app.world().resource::<ZoneClientUiState>().pending.is_empty());

    let approve = app
        .world_mut()
        .spawn(action_button(
            pending.target.clone(),
            MemberCommand::Decide {
                editor: None,
                request_id: pending.request_id,
                accept: true,
            },
            "Approve output".into(),
        ))
        .id();
    app.world_mut().trigger(TapActivate { entity: approve });
    let (run, mut rx) = task(&mut app);
    let mut unavailable = pending;
    unavailable.status = ZoneJoinStatus::Committed;
    unavailable.output = Some(ZoneJoinOutput {
        device_id: "speaker".into(),
        share_revision: 1,
    });
    unavailable.output_result = Some(ZoneJoinOutputResult::Unavailable);
    match rx.recv().await.unwrap() {
        Ivk::RespondZoneJoin(reply, params) => {
            assert_eq!(params.request_id, unavailable.request_id);
            reply.send(Ok(unavailable.clone())).unwrap();
        }
        _ => panic!("approval must use the original request"),
    }
    run.await.unwrap().unwrap().apply(app.world_mut());
    app.world_mut().flush();
    assert_eq!(app.world().resource::<JoinUpdates>().0.last(), Some(&unavailable));
    let i18n = app.world().resource::<I18n>().clone();
    let expected_status = i18n.t("zone-clients-output-unavailable");
    app.world_mut()
        .spawn(Children::spawn(SpawnWith(move |rows: &mut RelatedSpawner<ChildOf>| {
            request_row(rows, &unavailable, true, &i18n, None)
        })));
    let mut texts = app.world_mut().query::<&Text>();
    assert!(texts.iter(app.world()).any(|text| text.0 == "Living room"));
    assert!(texts.iter(app.world()).any(|text| text.0 == expected_status));
}

#[tokio::test]
async fn reopened_invitation_resends_the_retained_request() {
    let mut app = app();
    let invite = ZoneJoinRequest {
        invitation: true,
        host_consented: true,
        client_consented: false,
        initial_capabilities: ZoneCapabilities::ALL,
        ..request()
    };
    let row = invite.clone();
    let i18n = app.world().resource::<I18n>().clone();
    app.world_mut()
        .spawn(Children::spawn(SpawnWith(move |rows: &mut RelatedSpawner<ChildOf>| {
            request_row(rows, &row, true, &i18n, None)
        })));
    let entity = button(app.world_mut(), "Resend invitation");
    app.world_mut().trigger(TapActivate { entity });
    let (run, mut rx) = task(&mut app);
    let Ivk::InviteZoneClient(reply, params) = rx.recv().await.unwrap() else {
        panic!("expected invitation resend")
    };
    assert_eq!(params.retry_request_id, Some(invite.request_id));
    assert_eq!(params.client_endpoint_id, invite.client_endpoint_id);
    assert_eq!(params.target, invite.target);
    reply.send(Ok(invite.clone())).unwrap();
    run.await.unwrap().unwrap().apply(app.world_mut());
    assert_eq!(app.world().resource::<JoinUpdates>().0.last(), Some(&invite));
}

#[test]
fn zone_shared_membership_rows_only_request_missing_consent() {
    for (host_view, host_ok, client_ok, resending) in [
        (true, false, false, false),
        (true, true, false, false),
        (false, false, true, false),
        (false, true, false, false),
        (false, true, true, true),
        (false, true, false, true),
    ] {
        let mut app = app();
        let mut request = request();
        request.host_consented = host_ok;
        request.client_consented = client_ok;
        if resending {
            request.invitation = true;
            request.status = ZoneJoinStatus::Preparing;
        }
        let i18n = app.world().resource::<I18n>().clone();
        app.world_mut()
            .spawn(Children::spawn(SpawnWith(move |rows: &mut RelatedSpawner<ChildOf>| {
                request_row(rows, &request, host_view, &i18n, None)
            })));
        let needs_consent = !resending && if host_view { !host_ok } else { !client_ok };
        let world = app.world_mut();
        let labels: Vec<_> = world.query::<&Text>().iter(world).map(|text| text.0.as_str()).collect();
        assert_eq!(labels.contains(&"Decline"), needs_consent);
        assert_eq!(labels.contains(&"Cancel request"), !needs_consent && !resending);
        if resending {
            assert!(labels.contains(&if client_ok {
                "Resend acceptance"
            } else {
                "Resend decline"
            }));
        }
    }
}

#[tokio::test]
async fn zone_output_usage_shows_known_region_while_joined_host_is_pending() {
    let mut app = app();
    app.add_observer(device_usage::load_device_usage);
    let local = crate::zone_test_support::target("local");
    let remote = request().target;
    app.world_mut().spawn(device_usage_row(
        "speaker".into(),
        "Usage".into(),
        None,
        None,
        local.host_endpoint_id,
    ));
    let (run, mut requests) = task(&mut app);
    let Ivk::GetDeviceZoneUsage(reply, params) = requests.recv().await.unwrap() else {
        panic!("local usage")
    };
    assert!(matches!(params.scope, DeviceZoneUsageScope::Local));
    reply
        .send(Ok(DeviceZoneUsage {
            zones: vec![ZoneSummary {
                target: local,
                name: "Living room".into(),
            }],
            pending: vec![remote.clone()],
            unavailable: false,
        }))
        .unwrap();
    run.await.unwrap().unwrap().apply(app.world_mut());
    let (run, mut requests) = task(&mut app);
    let Ivk::GetDeviceZoneUsage(reply, params) = requests.recv().await.unwrap() else {
        panic!("joined usage")
    };
    assert!(matches!(params.scope, DeviceZoneUsageScope::Joined(ref target) if target == &remote));
    let known = button(app.world_mut(), "Living room");
    let loading = app.world().resource::<I18n>().t("zone-clients-usage-loading");
    assert!(
        app.world_mut()
            .query::<&Text>()
            .iter(app.world())
            .any(|t| t.0 == loading)
    );
    reply
        .send(Ok(DeviceZoneUsage {
            zones: vec![ZoneSummary {
                target: remote,
                name: "Kitchen".into(),
            }],
            pending: vec![],
            unavailable: false,
        }))
        .unwrap();
    run.await.unwrap().unwrap().apply(app.world_mut());
    app.world_mut().flush();
    assert_eq!(button(app.world_mut(), "Living room"), known);
    assert_ne!(button(app.world_mut(), "Kitchen"), known);
    assert!(
        !app.world_mut()
            .query::<&Text>()
            .iter(app.world())
            .any(|t| t.0 == loading)
    );
}

#[tokio::test]
async fn zone_output_usage_empty_offers_add_only_when_usage_is_known() {
    for (unavailable, system_default) in [(false, false), (true, false), (false, true), (true, true)] {
        let mut app = app();
        app.add_observer(load_device_policy)
            .add_observer(device_usage::load_device_usage);
        app.init_resource::<UsageTargets>();
        app.add_observer(|event: On<OpenZoneMemberDetails>, mut targets: ResMut<UsageTargets>| {
            targets.0.push(event.target.clone());
        });
        app.world_mut().spawn(device_usage_row(
            "speaker".into(),
            "Loading".into(),
            Some(Entity::PLACEHOLDER),
            system_default
                .then(|| crate::zone_test_support::target(lianyin_share::structs::player_state::DEFAULT_ZONE_ID)),
            crate::zone_test_support::target("test").host_endpoint_id,
        ));
        let (run, mut rx) = task(&mut app);
        match rx.recv().await.unwrap() {
            Ivk::GetDeviceZoneUsage(reply, _) => reply
                .send(Ok(DeviceZoneUsage {
                    pending: vec![],
                    zones: Vec::new(),
                    unavailable,
                }))
                .unwrap(),
            _ => panic!("usage must use the existing device usage request"),
        }
        run.await.unwrap().unwrap().apply(app.world_mut());
        let texts = app
            .world_mut()
            .query::<&Text>()
            .iter(app.world())
            .map(|text| text.0.clone())
            .collect::<Vec<_>>();
        assert_eq!(
            texts.iter().any(|text| text == "No known regions use this output"),
            !unavailable && !system_default
        );
        assert_eq!(
            texts.iter().any(|text| text == "Add to zone"),
            !unavailable && !system_default
        );
        assert_eq!(texts.iter().any(|text| text == "Default"), system_default);
        if system_default {
            let link = button(app.world_mut(), "Default");
            app.world_mut().trigger(TapActivate { entity: link });
            app.world_mut().flush();
            assert_eq!(
                app.world().resource::<UsageTargets>().0[0].zone_id,
                lianyin_share::structs::player_state::DEFAULT_ZONE_ID
            );
        }
    }
}

#[tokio::test]
async fn zone_shared_membership_device_policy_serializes_save_and_keeps_policy_on_usage_failure() {
    let mut app = app();
    app.add_observer(load_device_policy)
        .add_observer(device_usage::load_device_usage);
    let row = app
        .world_mut()
        .spawn(device_policy_row("speaker".into(), false, "Policy".into()))
        .id();
    let (run, mut rx) = task(&mut app);
    let policy = DeviceZoneJoinPolicy {
        require_zone_membership: true,
        allow_provider_join_zone: true,
    };
    match rx.recv().await.unwrap() {
        Ivk::GetDeviceZoneJoinPolicy(reply, _) => {
            reply.send(Ok(policy)).unwrap();
        }
        _ => panic!(),
    }
    run.await.unwrap().unwrap().apply(app.world_mut());
    // Usage is loaded by its own detail panel; its failure must leave the
    // already loaded policy and toggle intact.
    app.world_mut().spawn(device_usage_row(
        "speaker".into(),
        "Usage".into(),
        None,
        None,
        crate::zone_test_support::target("test").host_endpoint_id,
    ));
    let (run, mut rx) = task(&mut app);
    match rx.recv().await.unwrap() {
        Ivk::GetDeviceZoneUsage(reply, _) => {
            reply.send(Err(anyhow::anyhow!("offline"))).unwrap();
        }
        _ => panic!(),
    }
    run.await.unwrap().unwrap().apply(app.world_mut());
    let toggle = app
        .world_mut()
        .query_filtered::<Entity, With<bevy::ui_widgets::Checkbox>>()
        .single(app.world())
        .unwrap();
    assert!(app.world().get::<Checked>(toggle).is_some());
    app.world_mut().entity_mut(toggle).trigger(|source| ValueChange {
        source,
        value: false,
        is_final: true,
    });
    app.world_mut().entity_mut(toggle).trigger(|source| ValueChange {
        source,
        value: true,
        is_final: true,
    });
    app.world_mut().flush();
    assert_eq!(app.world().resource::<Tasks>().0.len(), 1);
    assert!(app.world().get::<InteractionDisabled>(toggle).is_some());
    let (run, mut rx) = task(&mut app);
    match rx.recv().await.unwrap() {
        Ivk::SetDeviceZoneJoinPolicy(reply, params) => {
            assert!(!params.enabled);
            reply
                .send(Ok(DeviceZoneJoinPolicy {
                    require_zone_membership: false,
                    ..policy
                }))
                .unwrap();
        }
        _ => panic!(),
    }
    // Closing the old dialog while saving must not mutate a later row.
    app.world_mut().entity_mut(row).despawn();
    run.await.unwrap().unwrap().apply(app.world_mut());
    assert!(app.world().get_entity(row).is_err());
}

// T2: failed one-shot Invoke followed by the actual cache/observer ingress.
// Reuses the existing in-memory UI task fixture; no IO or retry loop.
#[tokio::test]
async fn zone_shared_control_details_apply_membership_before_observation_and_client_directory() {
    use lianyin_share::structs::{
        identity::{DeviceType, LocalIdentityInfo},
        player_state::{PlaybackState, ZoneInfo},
    };
    let join = request();
    let target = join.target.clone();
    let mut app = app();
    app.add_observer(load_dialog);
    live_details::register(&mut app);
    app.init_resource::<crate::ui::player_state_cache::PlayerStateCache>();
    let status = app.world_mut().spawn(Text::new("loading")).id();
    let owner = app
        .world_mut()
        .spawn(ZoneClientDialogBody {
            view: DialogView::Details(target.clone()),
            generation: Uuid::new_v4(),
            status,
        })
        .id();
    let (run, mut rx) = task(&mut app);
    let Ivk::GetLocalIdentity(reply) = rx.recv().await.unwrap() else {
        panic!("local identity request")
    };
    reply
        .send(Ok(LocalIdentityInfo {
            public_key: target.host_endpoint_id.to_string(),
            display_name: "Hosting client".into(),
            device_type: DeviceType::Desktop,
        }))
        .unwrap();
    let Ivk::GetZoneMemberDetails(reply, details) = rx.recv().await.unwrap() else {
        panic!("expected member details")
    };
    let advanced = app
        .world_mut()
        .resource_mut::<crate::ui::player_state_cache::PlayerStateCache>()
        .begin_shared_observation(&target, 1);
    assert!(advanced);
    app.world_mut()
        .trigger(crate::ui::ui_event::ZoneSharedStateChanged { target: target.clone() });
    assert_eq!(app.world().get::<Text>(status).unwrap().0, "loading");
    assert_eq!(details.target, target);
    reply
        .send(Ok(ZoneMemberDetails {
            target: target.clone(),
            revision: 1,
            info: ZoneInfo {
                id: target.zone_id.clone(),
                name: "Living room".into(),
                playback_state: PlaybackState::Paused,
                current_track: None,
                volume: 1.0,
                devices: vec!["speaker".into()],
                output_device_names: Default::default(),
                sort_order: 0,
            },
            members: Vec::new(),
            joins: vec![join],
            output_levels: Default::default(),
            output_channels: Default::default(),
            output_device_names: HashMap::from([("speaker".into(), "Saved speaker".into())]),
        }))
        .unwrap();
    let mut queue = tokio::select! {
        biased;
        result = run => result.unwrap().unwrap(),
        Some(_) = rx.recv() => panic!("member details must mount without supplemental reads"),
    };
    queue.apply(app.world_mut());
    app.world_mut().flush();
    let world = app.world_mut();
    assert!(world.get::<Text>(status).unwrap().0.is_empty());
    let approve = world.resource::<I18n>().t("zone-clients-approve");
    let labels = world
        .query::<&Text>()
        .iter(world)
        .map(|text| text.0.clone())
        .collect::<Vec<_>>();
    assert!(world.get::<Children>(owner).is_some());
    assert!(labels.iter().any(|label| label == "Saved speaker"));
    assert!(labels.contains(&approve));
}

#[tokio::test]
async fn zone_shared_control_details_recover_after_initial_read_failure() {
    use crate::ui::player_state_cache::PlayerStateCache;
    use lianyin_share::structs::{
        emit::{ZoneSharedObservationMsg, ZoneSharedObservationUpdate},
        identity::{DeviceType, LocalIdentityInfo},
        player_state::{
            PlaybackState, PlayerState, ZoneControlAuthoritySnapshot, ZoneControlAuthorityState, ZoneSyncSnapshot,
        },
    };
    let mut target = request().target;
    target.host_endpoint_id = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
        .parse()
        .unwrap();
    let local = crate::zone_test_support::target("local");
    let mut app = app();
    let mut cache = PlayerStateCache::default();
    cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
        local_endpoint_id: Some(local.host_endpoint_id),
        control_authority_revision: 1,
        authority: ZoneControlAuthorityState::Active { target: local.clone() },
        summaries: Vec::new(),
    });
    app.insert_resource(cache);
    app.world_mut().spawn(ZoneOutputNames {
        viewer: local.host_endpoint_id,
        names: HashMap::from([
            ("speaker".into(), "Local speaker".into()),
            (
                format!("remote:{}:speaker", target.host_endpoint_id),
                "Remote speaker".into(),
            ),
        ]),
    });
    app.add_observer(load_dialog)
        .add_observer(refresh_dialog)
        .add_observer(on_shared_name_changed);
    app.add_systems(Update, sync_detail_refresh);
    let remote_name = app
        .world_mut()
        .spawn(target_name_label(target.clone(), "Old remote name".into()))
        .id();
    let mut same_id_local = target.clone();
    same_id_local.host_endpoint_id = local.host_endpoint_id;
    let local_name = app
        .world_mut()
        .spawn(target_name_label(same_id_local, "Local name".into()))
        .id();
    live_details::register(&mut app);
    let status = app.world_mut().spawn(Text::new("loading")).id();
    let refresh = app
        .world_mut()
        .spawn((
            ZoneDetailRefresh(status),
            Node {
                display: Display::None,
                ..default()
            },
        ))
        .id();
    let owner = app
        .world_mut()
        .spawn(ZoneClientDialogBody {
            view: DialogView::Details(target.clone()),
            generation: Uuid::from_u128(12),
            status,
        })
        .id();
    let retry = app.world_mut().spawn(refresh_button(owner, "Refresh".into())).id();
    app.world_mut().entity_mut(refresh).add_child(retry);
    let title = app.world_mut().spawn(Text::new("Old dialog title")).id();
    let subtitle = app.world_mut().spawn(Text::new("Old host")).id();
    app.world_mut()
        .spawn(dialog_surface::Heading { title, subtitle })
        .add_child(owner);
    let (run, mut rx) = task(&mut app);
    let Ivk::GetLocalIdentity(reply) = rx.recv().await.unwrap() else {
        panic!("local identity request")
    };
    reply
        .send(Ok(LocalIdentityInfo {
            public_key: local.host_endpoint_id.to_string(),
            display_name: "Viewer".into(),
            device_type: DeviceType::Desktop,
        }))
        .unwrap();
    let Ivk::GetZoneMemberDetails(reply, params) = rx.recv().await.unwrap() else {
        panic!("details request")
    };
    assert_eq!(params.target, target);
    reply.send(Err(ZoneAccessError::HostUnavailable.into())).unwrap();
    run.await.unwrap().unwrap().apply(app.world_mut());
    assert!(!app.world().get::<Text>(status).unwrap().0.is_empty());
    app.update();
    assert_eq!(
        app.world().get::<Node>(refresh).unwrap().display,
        Display::Flex,
        "retry remains available when details fail"
    );
    assert!(app.world().get::<Children>(owner).is_none());
    app.world_mut().trigger(TapActivate { entity: retry });
    app.update();
    assert_eq!(
        app.world().get::<Text>(status).unwrap().0,
        app.world().resource::<I18n>().t("zone-clients-loading")
    );
    assert_eq!(app.world().get::<Node>(refresh).unwrap().display, Display::None);
    let (run, mut rx) = task(&mut app);
    let Ivk::GetLocalIdentity(reply) = rx.recv().await.unwrap() else {
        panic!("retry requests local identity")
    };
    reply
        .send(Ok(LocalIdentityInfo {
            public_key: local.host_endpoint_id.to_string(),
            display_name: "Viewer".into(),
            device_type: DeviceType::Desktop,
        }))
        .unwrap();
    let Ivk::GetZoneMemberDetails(reply, params) = rx.recv().await.unwrap() else {
        panic!("retry requests zone details")
    };
    assert_eq!(params.target, target);
    reply.send(Err(ZoneAccessError::HostUnavailable.into())).unwrap();
    run.await.unwrap().unwrap().apply(app.world_mut());
    app.update();
    assert_eq!(app.world().get::<Node>(refresh).unwrap().display, Display::Flex);
    let snapshot = ZoneSharedSnapshot {
        workspace: lianyin_share::structs::zone_control::ZoneQueues {
            target: target.clone(),
            revision: 0,
            queues: Vec::new(),
        },
        queue_metadata: None,
        target: target.clone(),
        host_runtime_epoch: Uuid::from_u128(1),
        output_levels: Default::default(),
        output_device_names: Default::default(),
        snapshot_revision: 1,
        input_id: 0,
        playback_intent: PlaybackState::Paused,
        name: "Recovered room".into(),
        player: PlayerState {
            zone_id: target.zone_id.clone(),
            ..Default::default()
        },
        sync: ZoneSyncSnapshot {
            zone_id: target.zone_id.clone(),
            ..Default::default()
        },
        devices: vec!["speaker".into()],
        members: vec![ZoneClientMembership {
            endpoint_id: local.host_endpoint_id,
            relationship_epoch: 1,
            membership_id: Uuid::from_u128(2),
            capabilities: ZoneCapabilities::default(),
        }],
        overlay: None,
        caller_capabilities: ZoneCapabilities::default(),
        queues: Vec::new(),
        cleanup: Vec::new(),
    };
    for update in [
        ZoneSharedObservationUpdate::Started,
        ZoneSharedObservationUpdate::Snapshot(Box::new(snapshot)),
    ] {
        let applied = app
            .world_mut()
            .resource_mut::<PlayerStateCache>()
            .apply_shared_observation(&ZoneSharedObservationMsg {
                target: target.clone(),
                generation: 1,
                update,
            });
        if applied {
            app.world_mut()
                .trigger(crate::ui::ui_event::ZoneSharedStateChanged { target: target.clone() });
        }
        app.world_mut().flush();
    }
    app.update();
    let world = app.world_mut();
    assert_eq!(world.get::<Text>(remote_name).unwrap().0, "Recovered room");
    assert_eq!(
        world.get::<Text>(local_name).unwrap().0,
        "Local name",
        "same Zone ID on a different host is not renamed"
    );
    assert_eq!(
        world.get::<Text>(title).unwrap().0,
        "Recovered room",
        "the live snapshot updates the actual dialog header"
    );
    let host_label = world.resource::<I18n>().t("connection-zone-host");
    assert!(
        world
            .get::<Text>(subtitle)
            .unwrap()
            .0
            .starts_with(&format!("{host_label} ")),
        "updating the zone title must retain a host subtitle"
    );
    assert!(
        world
            .query::<&Text>()
            .iter(world)
            .any(|text| text.0 == "Recovered room")
    );
    assert!(
        world
            .query::<&Text>()
            .iter(world)
            .any(|text| text.0 == "Remote speaker")
    );
    assert_eq!(world.get::<Text>(status).unwrap().0, "");
    assert_eq!(
        world.get::<Node>(refresh).unwrap().display,
        Display::None,
        "healthy details need no refresh button"
    );
    assert!(
        world.resource::<Tasks>().0.is_empty(),
        "the baseline repairs the view without another fetch"
    );
    assert_eq!(
        world.resource::<PlayerStateCache>().effective_current_target(),
        Some(&local)
    );
    let mut fresh = world
        .resource::<PlayerStateCache>()
        .observed_snapshot(&target)
        .unwrap()
        .clone();
    #[cfg(not(target_os = "ios"))]
    {
        let title = world.resource::<I18n>().t("receiver-title");
        for granted in [true, false] {
            fresh.snapshot_revision += 1;
            fresh.caller_capabilities = if granted {
                ZoneCapabilities::try_from(Permissions::ZONE_OVERLAY).unwrap()
            } else {
                ZoneCapabilities::default()
            };
            fresh.members[0].capabilities = fresh.caller_capabilities;
            assert!(
                world
                    .resource_mut::<PlayerStateCache>()
                    .apply_shared_observation(&ZoneSharedObservationMsg {
                        target: target.clone(),
                        generation: 1,
                        update: ZoneSharedObservationUpdate::Snapshot(Box::new(fresh.clone())),
                    })
            );
            world.trigger(crate::ui::ui_event::ZoneSharedStateChanged { target: target.clone() });
            world.flush();
            assert_eq!(world.query::<&Text>().iter(world).any(|text| text.0 == title), granted);
        }
    }
    fresh.name = "New name from host".into();
    fresh.snapshot_revision += 1;
    let mut joined = [JoinedZoneTarget {
        target: target.clone(),
        relationship_epoch: 1,
        name: "Old name".into(),
        membership_id: Uuid::from_u128(2),
        status: JoinedZoneStatus::Joined,
    }];
    update_joined_names(world, &mut joined, &HashMap::from([(target.clone(), fresh.into())]));
    assert_eq!(world.get::<Text>(remote_name).unwrap().0, "New name from host");
    assert_eq!(world.get::<Text>(local_name).unwrap().0, "Local name");
    assert_eq!(
        world.resource::<ZoneClientUiState>().joined_names.get(&target).unwrap(),
        "New name from host"
    );
    let mut replacement = world
        .resource::<PlayerStateCache>()
        .observed_snapshot(&target)
        .unwrap()
        .clone();
    replacement.host_runtime_epoch = Uuid::from_u128(501);
    replacement.name = "New host name".into();
    update_joined_names(
        world,
        &mut joined,
        &HashMap::from([(target.clone(), replacement.into())]),
    );
    world.trigger(crate::ui::ui_event::ZoneSharedStateChanged { target: target.clone() });
    world.flush();
    assert_eq!(
        world.get::<Text>(remote_name).unwrap().0,
        "New host name",
        "the previous runtime observation must not undo a fresh host baseline"
    );
    assert!(
        world
            .resource_mut::<PlayerStateCache>()
            .apply_shared_observation(&ZoneSharedObservationMsg {
                target: target.clone(),
                generation: 1,
                update: ZoneSharedObservationUpdate::Stopped,
            })
    );
    world.trigger(crate::ui::ui_event::ZoneSharedStateChanged { target: target.clone() });
    world.flush();
    assert_eq!(
        world.get::<Text>(remote_name).unwrap().0,
        "New host name",
        "a stopped old observation must not undo a fresh name"
    );
    assert!(
        world
            .resource_mut::<PlayerStateCache>()
            .begin_shared_observation(&target, 2)
    );
    world.trigger(crate::ui::ui_event::ZoneSharedStateChanged { target });
    world.flush();
    assert_eq!(
        world.get::<Text>(remote_name).unwrap().0,
        "New host name",
        "reopening an observation must not replay its retained old baseline"
    );
}

#[test]
fn zone_channels_preset_and_wiring_share_one_device_delta() {
    use super::channels::draft::{Draft, Jack, Role};
    use lianyin_share::structs::audio_format::ChannelSource::{Fc, L, R};
    use serde_json::json;
    let saved = serde_json::from_value(json!({"remote:office:speaker": {"3":["FC"]}})).unwrap();
    let mut draft = Draft::new([("speaker", 2), ("remote:office:speaker", 0)], &saved);
    let input = Jack::Input(0, 1.try_into().unwrap());
    let absent = Jack::Input(1, 3.try_into().unwrap());

    draft.assign(0, Role::Left);
    draft.pick(input);
    draft.pick(Jack::Source(R));
    assert_eq!(draft.role(0), None);
    assert_eq!(
        serde_json::to_value(draft.changes()).unwrap(),
        json!({"speaker":{"1":["L","R"],"2":["L"]}})
    );
    draft.pick(Jack::Source(R));
    assert_eq!(draft.role(0), Some(Role::Left));
    draft.pick(input);
    draft.pick(Jack::Source(L));
    draft.pick(input);
    draft.pick(Jack::Input(0, 2.try_into().unwrap()));
    assert_eq!(serde_json::to_value(draft.changes()).unwrap(), json!({"speaker":{}}));
    assert!(draft.outputs[0].silent());
    draft.assign(0, Role::Auto);
    assert!(!draft.outputs[0].silent());
    assert!(draft.changes().is_empty());

    // An offline device with no width may only disconnect a saved port.
    draft.pick(absent);
    assert!(draft.changes().is_empty());
    draft.pick(Jack::Source(Fc));
    draft.pick(absent);
    assert_eq!(
        serde_json::to_value(draft.changes()).unwrap(),
        json!({"remote:office:speaker":{}})
    );
    draft.assign(1, Role::Auto);
    assert_eq!(
        serde_json::to_value(draft.changes()).unwrap(),
        json!({"remote:office:speaker":null})
    );
}

#[test]
fn zone_output_labels_prefer_current_names_then_saved_names_and_provider() {
    use lianyin_share::structs::player_state::{PlaybackState, ZoneInfo};

    let mut app = app();
    live_details::register(&mut app);
    let target = request().target;
    let provider = request().client_endpoint_id;
    let saved_id = format!("remote:{provider}:speaker-a");
    let unknown_id = format!("remote:{provider}:speaker-b");
    let default_id = format!("remote:{provider}:default");
    let details = ZoneMemberDetails {
        target: target.clone(),
        revision: 1,
        info: ZoneInfo {
            id: target.zone_id.clone(),
            name: "Room".into(),
            playback_state: PlaybackState::Paused,
            current_track: None,
            volume: 1.0,
            devices: vec![saved_id.clone(), unknown_id.clone(), default_id.clone()],
            output_device_names: Default::default(),
            sort_order: 0,
        },
        members: Vec::new(),
        joins: Vec::new(),
        output_levels: Default::default(),
        output_channels: Default::default(),
        output_device_names: HashMap::from([
            (saved_id.clone(), "Saved speaker".into()),
            (default_id.clone(), "Saved default".into()),
        ]),
    };
    let providers = HashMap::from([(provider, "Laptop".to_string())]);
    let (cached, fallback) = detail_output_names(&details, &providers, &crate::i18n::build_i18n("en"));
    let holder = app.world_mut().spawn((cached, fallback)).id();
    let spawn_label = |world: &mut World, device: String| {
        let entity = world
            .spawn((
                Text::new("Audio output"),
                live_details::OutputLabel::new(target.clone(), device),
            ))
            .id();
        world.flush();
        entity
    };
    let saved = spawn_label(app.world_mut(), saved_id.clone());
    let unknown = spawn_label(app.world_mut(), unknown_id);
    let default = spawn_label(app.world_mut(), default_id);
    assert_eq!(app.world().get::<Text>(saved).unwrap().0, "Saved speaker");
    assert_eq!(app.world().get::<Text>(default).unwrap().0, "Saved default");
    assert_eq!(app.world().get::<Text>(unknown).unwrap().0, "Laptop · Output");
    app.update();
    app.world_mut()
        .get_mut::<ZoneOutputCachedNames>(holder)
        .unwrap()
        .names
        .insert(saved_id.clone(), "Renamed speaker".into());
    app.update();
    assert_eq!(app.world().get::<Text>(saved).unwrap().0, "Renamed speaker");
    app.world_mut().spawn(ZoneOutputNames {
        viewer: target.host_endpoint_id,
        names: HashMap::from([(saved_id.clone(), "Laptop:Current speaker".into())]),
    });
    let current = spawn_label(app.world_mut(), saved_id.clone());
    assert_eq!(app.world().get::<Text>(current).unwrap().0, "Laptop:Current speaker");
    let detail = app.world_mut().spawn(Text::new("Output")).id();
    live_details::OutputLabel::bind(app.world_mut(), detail, &target, &saved_id, Some("Laptop"), None);
    assert_eq!(app.world().get::<Text>(detail).unwrap().0, "Current speaker");
}

// T2: a real detail observer must return to the immediately underlying Zone,
// while an identical zone ID on another host still opens its own detail.
#[test]
fn output_zone_link_returns_to_matching_underlying_zone_only() {
    use crate::plugin::svg_icon::{Icons, ResSvgIcons};
    use crate::ui::popup::PopupLayer;
    use bevy_resvg::vector::asset::SvgAsset;
    #[derive(Resource, Default)]
    struct DeferredCount(usize);
    let mut app = app();
    app.init_resource::<Assets<Image>>().init_asset::<SvgAsset>();
    let asset_server = app.world().resource::<AssetServer>().clone();
    app.insert_resource(ResSvgIcons {
        icons: Icons::new(asset_server),
    });
    app.init_resource::<DeferredCount>();
    app.add_plugins(ui_widget::DialogPlugin);
    app.add_observer(open_details);
    app.add_observer(|_: On<DeferredTask>, mut count: ResMut<DeferredCount>| count.0 += 1);
    let layer = app.world_mut().spawn((PopupLayer, Node::default())).id();
    let zone_overlay = app
        .world_mut()
        .spawn((ui_widget::dialog_overlay_bundle(), ChildOf(layer)))
        .id();
    let target = crate::zone_test_support::target("shared-room");
    app.world_mut().spawn((
        ZoneClientDialogBody {
            view: DialogView::Details(target.clone()),
            generation: Uuid::new_v4(),
            status: Entity::PLACEHOLDER,
        },
        ChildOf(zone_overlay),
    ));
    let output_overlay = app
        .world_mut()
        .spawn((ui_widget::dialog_overlay_bundle(), ChildOf(layer)))
        .id();
    app.world_mut().entity_mut(output_overlay).insert(GlobalZIndex(101));
    let source = app.world_mut().spawn((Node::default(), ChildOf(output_overlay))).id();
    let mut other_host = target.clone();
    other_host.host_endpoint_id = request().client_endpoint_id;
    assert_ne!(other_host.host_endpoint_id, target.host_endpoint_id);
    app.world_mut().trigger(OpenZoneMemberDetails {
        target: other_host,
        above: true,
        source: Some(source),
    });
    app.world_mut().flush();
    assert!(app.world().get_entity(output_overlay).is_ok());
    assert_eq!(
        app.world().resource::<DeferredCount>().0,
        1,
        "another host must open its own Zone"
    );
    app.world_mut().trigger(OpenZoneMemberDetails {
        target,
        above: true,
        source: Some(source),
    });
    app.world_mut().flush();
    assert!(app.world().get_entity(output_overlay).is_err());
    assert!(app.world().get_entity(zone_overlay).is_ok());
    assert_eq!(
        app.world().resource::<DeferredCount>().0,
        1,
        "returning must not open another Zone dialog"
    );
}

#[test]
fn deferred_zone_details_stay_with_the_active_player_page() {
    use crate::{
        plugin::back_navigation::{BackNavigationPlugin, handle_back_now},
        router_setup::{
            PageArgs, PageNavigationState, R_HOME, R_PLAYER,
            test_support::{TestNavigationPlugin, push_page_fixture, register_page_fixture, settle_navigation},
        },
        ui::view::player,
    };
    use bevy::{input::InputPlugin, input_focus::InputFocusPlugin, window::PrimaryWindow};
    use bevy_resvg::vector::asset::SvgAsset;
    use ui_widget::design_system as ds;

    for leave_before_mount in [false, true] {
        // Real detail observer, deferred scheduler, router activation and Modal
        // registry. Only the backend task boundary is captured, without IO.
        let mut app = App::new();
        app.add_plugins((
            MinimalPlugins,
            bevy::window::WindowPlugin {
                primary_window: None,
                ..default()
            },
            bevy::asset::AssetPlugin::default(),
            bevy::scene::ScenePlugin,
            InputPlugin,
            InputFocusPlugin,
            ds::DesignSystemPlugin,
            TestNavigationPlugin,
            ui_widget::DialogPlugin,
            BackNavigationPlugin,
        ))
        .init_resource::<Assets<Image>>()
        .init_asset::<Font>()
        .init_asset::<SvgAsset>()
        .init_resource::<ZoneClientUiState>()
        .init_resource::<Tasks>()
        .insert_resource(crate::i18n::build_i18n("en"))
        .add_observer(open_details)
        .add_observer(load_dialog)
        .add_observer(|mut event: On<AsyncTask>, mut tasks: ResMut<Tasks>| {
            tasks.0.push(AsyncTask(event.0.take()));
        });
        crate::plugin::async_task::install_deferred_tasks(&mut app);
        let icons = crate::plugin::svg_icon::Icons::new(app.world().resource::<AssetServer>().clone());
        app.insert_resource(ResSvgIcons { icons });
        app.world_mut().spawn((Window::default(), PrimaryWindow));
        register_page_fixture(&mut app, R_PLAYER, player::build);
        app.finish();
        app.cleanup();
        push_page_fixture(app.world_mut(), R_HOME, PageArgs::new());
        settle_navigation(&mut app);
        push_page_fixture(app.world_mut(), R_PLAYER, PageArgs::new());
        settle_navigation(&mut app);
        let page = app
            .world()
            .resource::<PageNavigationState>()
            .current()
            .unwrap()
            .instance()
            .unwrap();
        // The production router already owns the shared popup layer.
        let layer = app
            .world_mut()
            .query_filtered::<Entity, With<PopupLayer>>()
            .single(app.world())
            .unwrap();
        assert!(app.world().get::<player::PlayerAppearance>(page).is_some());
        let source = app.world_mut().spawn((Node::default(), ChildOf(page))).id();
        assert_eq!(dialog_surface::context(app.world(), layer, Some(source)).host, page);
        app.world_mut().trigger(OpenZoneMemberDetails {
            target: crate::zone_test_support::target("room"),
            above: false,
            source: Some(source),
        });
        app.world_mut().flush();
        assert_eq!(
            app.world().resource::<ds::OpenOverlays>().top(),
            None,
            "details have not mounted yet"
        );
        assert!(app.world().resource::<Tasks>().0.is_empty());

        if leave_before_mount {
            handle_back_now(app.world_mut());
            assert!(app.world().resource::<PageNavigationState>().has_pending());
            settle_navigation(&mut app);
            assert_eq!(
                app.world()
                    .resource::<PageNavigationState>()
                    .current()
                    .unwrap()
                    .route_id,
                R_HOME
            );
            assert!(
                app.world().get_entity(page).is_ok(),
                "the router retains R_PLAYER while its deferred display is cancelled"
            );
        }
        for _ in 0..3 {
            app.update();
        }
        let dialogs = app
            .world_mut()
            .query_filtered::<Entity, With<dialog_surface::ZoneDialogSurface>>()
            .iter(app.world())
            .collect::<Vec<_>>();
        if leave_before_mount {
            assert!(
                dialogs.is_empty(),
                "late details must not open on an inactive player page"
            );
            assert_eq!(app.world().resource::<ds::OpenOverlays>().top(), None);
            assert!(
                app.world().resource::<Tasks>().0.is_empty(),
                "cancelled display must not start a detail read"
            );
        } else {
            assert_eq!(dialogs.len(), 1, "a current page still opens details");
            assert_eq!(app.world().get::<ChildOf>(dialogs[0]).unwrap().parent(), page);
            assert!(
                app.world()
                    .get::<bevy_flair::prelude::ClassList>(dialogs[0])
                    .is_some_and(|classes| classes.contains("zone-details-barrier")),
                "the player entry uses the shared region details layout"
            );
            assert_eq!(app.world().resource::<ds::OpenOverlays>().top(), Some(dialogs[0]));
            assert_eq!(
                app.world().resource::<Tasks>().0.len(),
                1,
                "the real body observer starts its detail read"
            );
        }
    }
}
