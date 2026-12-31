//! T2: real Scene, overlay/input schedules and observation consumers. A helper
//! model cannot detect hidden focus theft, a lost input owner or a late commit.
use super::super::{NativeZoneSurface, native, surface};
use super::*;
use bevy::{
    camera::NormalizedRenderTarget,
    input::{
        ButtonState, InputPlugin,
        keyboard::{Key, KeyboardInput},
    },
    input_focus::{FocusCause, FocusedInput, InputFocus, InputFocusPlugin, tab_navigation::TabNavigationDisabled},
    picking::{
        backend::HitData,
        events::{Pointer, PointerDrag, PointerDragStart, PointerPress, PointerRelease},
        hover::PointerCaptureMap,
        pointer::{Location, PointerButton, PointerId},
    },
    ui::{ComputedUiRenderTargetInfo, UiGlobalTransform},
    ui_widgets::{ButtonPlugin, MenuPlugin, RequestClose, SliderDragState, SliderValue},
    window::WindowPlugin,
};
use lianyin_share::structs::{
    player_state::{PlayerState, ZoneControlAuthoritySnapshot, ZoneControlAuthorityState},
    query::PlayCursor,
    zone_control::*,
};
use ui_widget::design_system as ds;

#[derive(Resource, Default)]
struct Tasks(Vec<AsyncTask>);
fn app() -> App {
    use bevy::asset::AssetPlugin;
    let mut app = App::new();
    app.add_plugins((
        MinimalPlugins,
        WindowPlugin {
            primary_window: None,
            ..default()
        },
        AssetPlugin::default(),
        bevy::scene::ScenePlugin,
        InputPlugin,
        InputFocusPlugin,
        ButtonPlugin,
        MenuPlugin,
        bevy::ui_widgets::SliderPlugin,
        ui_widget::DragGuardPlugin,
        ds::DesignSystemPlugin,
    ))
    .init_asset::<bevy_resvg::vector::asset::SvgAsset>()
    .init_resource::<UiScale>()
    .init_resource::<PointerCaptureMap>()
    .init_resource::<ZonePopupUiState>()
    .init_resource::<ZoneVolumeRequests>()
    .init_resource::<Tasks>()
    .insert_resource(crate::i18n::build_i18n("en"))
    .add_observer(|mut event: On<AsyncTask>, mut tasks: ResMut<Tasks>| tasks.0.push(AsyncTask(event.0.take())))
    .add_observer(on_remote_quick_shared_state)
    .add_observer(on_popup_vol_slider_changed)
    .add_observer(register_remote_quick_part);
    native::install(&mut app);
    let icons = crate::plugin::svg_icon::Icons::new(app.world().resource::<AssetServer>().clone());
    app.insert_resource(ResSvgIcons { icons });
    let target = crate::zone_test_support::target("other");
    let mut cache = PlayerStateCache::default();
    cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
        local_endpoint_id: Some(target.host_endpoint_id),
        control_authority_revision: 1,
        authority: ZoneControlAuthorityState::Active {
            target: crate::zone_test_support::target("selected"),
        },
        summaries: vec![lianyin_share::structs::player_state::ZoneAuthoritySummary {
            zone_id: target.zone_id.clone(),
            sync_state: lianyin_share::structs::player_state::ZoneSyncState::Disabled,
            snapshot_version: Some(1),
            can_accept_controls: true,
            is_available: true,
        }],
    });
    cache.begin_shared_observation(&target, 1);
    cache.apply_shared_snapshot(1, &baseline(1, 20.0));
    app.insert_resource(cache);
    app.insert_resource(ZonePopupRoster {
        revision: 1,
        zones: vec![lianyin_share::structs::player_state::ZoneInfo {
            id: "other".into(),
            name: "Other".into(),
            playback_state: PlaybackState::Paused,
            current_track: None,
            volume: 0.5,
            devices: vec![],
            output_device_names: default(),
            sort_order: 0,
        }],
    });
    app
}
fn baseline(input: u64, percent: f32) -> ZoneSharedSnapshot {
    let target = crate::zone_test_support::target("other");
    ZoneSharedSnapshot {
        target: target.clone(),
        host_runtime_epoch: uuid::Uuid::from_u128(1),
        snapshot_revision: input,
        input_id: input,
        name: "Other".into(),
        playback_intent: PlaybackState::Paused,
        player: PlayerState {
            zone_id: target.zone_id.clone(),
            music_id: Some(uuid::Uuid::from_u128(u128::from(input)).into()),
            title: Some(format!("Track {input}")),
            music_list_id: Some("queue".into()),
            play_cursor: Some(PlayCursor::ExplicitEntry {
                entry_id: uuid::Uuid::from_u128(u128::from(input)).into(),
            }),
            playback_position: Some(lianyin_share::structs::player_state::PlaybackPosition {
                current_ms: 20_000,
                total_ms: 100_000,
                ..default()
            }),
            volume: Some(crate::ui::volume::percent_to_gain(percent)),
            ..default()
        },
        sync: default(),
        devices: vec![],
        output_levels: Default::default(),
        output_device_names: default(),
        members: vec![],
        overlay: None,
        caller_capabilities: ZoneCapabilities::ALL,
        workspace: ZoneQueues {
            target,
            revision: 0,
            queues: vec![],
        },
        queues: vec![],
        cleanup: vec![],
        queue_metadata: None,
    }
}
fn surface(app: &mut App) -> (Entity, Entity) {
    let opener = app.world_mut().spawn(Node::default()).id();
    let root = app
        .world_mut()
        .spawn_scene(ds::popover("Zone".into(), opener, default(), false, ()))
        .unwrap()
        .id();
    let body = app.world().get::<ds::PopoverParts>(root).unwrap().body;
    app.world_mut().entity_mut(root).insert((
        NativeZoneSurface,
        ChildOf(opener),
        native::NativeExtraExpansion(Some(crate::zone_test_support::target("other"))),
        ds::RetainedPopover,
        ds::PopoverOnClose(surface::cancel_input),
    ));
    native::mount(app.world_mut(), root, body);
    app.finish();
    app.cleanup();
    app.update();
    (root, opener)
}
fn bound<M: Component>(app: &mut App) -> Entity {
    app.world_mut()
        .query_filtered::<Entity, With<M>>()
        .single(app.world())
        .unwrap()
}
fn close(app: &mut App, root: Entity) {
    app.world_mut().trigger(RequestClose { source: root });
    app.world_mut().flush();
    app.update();
}
fn deliver(app: &mut App, input: u64, percent: f32) {
    assert!(
        app.world_mut()
            .resource_mut::<PlayerStateCache>()
            .apply_shared_snapshot(1, &baseline(input, percent))
    );
    app.world_mut().trigger(crate::ui::ui_event::ZoneSharedStateChanged {
        target: crate::zone_test_support::target("other"),
    });
    app.world_mut().flush();
}

#[test]
fn zone_popup_retained_close_reopen_preserves_entities_and_outside_focus() {
    let mut app = app();
    let (root, opener) = surface(&mut app);
    let slider = bound::<ZonePopupVolumeSlider>(&mut app);
    let body = bound::<ZoneExpandedSection>(&mut app);
    app.world_mut()
        .resource_mut::<InputFocus>()
        .set(slider, FocusCause::Navigated);
    close(&mut app, root);
    assert!(app.world().get_entity(body).is_ok());
    assert_eq!(app.world().get::<Node>(root).unwrap().display, Display::None);
    assert_eq!(
        app.world().get::<TabNavigationDisabled>(root),
        Some(&TabNavigationDisabled(true))
    );
    assert_eq!(app.world().resource::<ds::OpenOverlays>().top(), None);
    assert_eq!(app.world().resource::<InputFocus>().get(), Some(opener));
    for keyboard in [true, false] {
        assert!(ds::reopen_popover(app.world_mut(), root, opener, keyboard));
        native::refresh(app.world_mut(), root);
        app.update();
        assert_eq!(bound::<ZonePopupVolumeSlider>(&mut app), slider);
        assert_eq!(bound::<ZoneExpandedSection>(&mut app), body);
        let outside = app.world_mut().spawn(Node::default()).id();
        app.world_mut()
            .resource_mut::<InputFocus>()
            .set(outside, FocusCause::Navigated);
        close(&mut app, root);
        assert_eq!(app.world().resource::<InputFocus>().get(), Some(outside));
    }
    ds::reopen_popover(app.world_mut(), root, opener, false);
    app.update();
    app.world_mut()
        .resource_mut::<InputFocus>()
        .set(slider, FocusCause::Navigated);
    app.world_mut().get_mut::<Node>(opener).unwrap().display = Display::None;
    close(&mut app, root);
    assert_eq!(
        app.world().resource::<InputFocus>().get(),
        None,
        "a retained hidden opener cannot receive restored focus"
    );
    app.world_mut().get_mut::<Node>(opener).unwrap().display = Display::Flex;
    ds::reopen_popover(app.world_mut(), root, opener, false);
    app.update();
    app.world_mut()
        .resource_mut::<InputFocus>()
        .set(slider, FocusCause::Navigated);
    super::replay_surface(app.world_mut(), root, &[]);
    app.update();
    assert!(app.world().get_entity(slider).is_err());
    assert_eq!(app.world().resource::<InputFocus>().get(), Some(root));
    assert_eq!(app.world().resource::<ds::OpenOverlays>().top(), Some(root));
}

#[test]
fn remote_transport_switch_excludes_hidden_button_and_hands_off_focus() {
    use super::super::{RemoteQuickCard, RemoteQuickPart, RemoteQuickPartKind};
    use bevy::{
        ecs::system::SystemState,
        input_focus::tab_navigation::{NavAction, TabNavigation},
    };
    let mut app = app();
    let (root, _) = surface(&mut app);
    let body = app.world().get::<ds::PopoverParts>(root).unwrap().body;
    let snapshot = baseline(1, 20.0);
    let icons = app.world().resource::<ResSvgIcons>().icons.clone();
    let i18n = app.world().resource::<crate::i18n::I18n>().clone();
    let card = app
        .world_mut()
        .spawn_scene(native::remote(
            snapshot.target.host_endpoint_id,
            snapshot.target.clone(),
            uuid::Uuid::from_u128(1),
            "Other".into(),
            "Host".into(),
            Some(snapshot.into()),
            icons,
            i18n,
        ))
        .unwrap()
        .id();
    app.world_mut().entity_mut(card).insert(ChildOf(body));
    app.world_mut().flush();
    super::patch_remote_quick_card(app.world_mut(), card);
    let [play, pause] = [RemoteQuickPartKind::Play, RemoteQuickPartKind::Pause].map(|kind| {
        app.world_mut()
            .query::<(Entity, &RemoteQuickPart)>()
            .iter(app.world())
            .find_map(|(entity, part)| {
                (std::mem::discriminant(&part.kind) == std::mem::discriminant(&kind)).then_some(entity)
            })
            .unwrap()
    });
    // Layout visibility is independent of authored Display::None. No renderer is
    // needed to exercise the native Tab navigator's actual candidate selection.
    let entities = app
        .world_mut()
        .query_filtered::<Entity, With<Node>>()
        .iter(app.world())
        .collect::<Vec<_>>();
    for entity in entities {
        app.world_mut().entity_mut(entity).insert(InheritedVisibility::VISIBLE);
    }
    let mut navigation = SystemState::<TabNavigation>::new(app.world_mut());
    app.world_mut()
        .resource_mut::<InputFocus>()
        .set(play, FocusCause::Navigated);
    assert_ne!(
        navigation
            .get(app.world())
            .unwrap()
            .navigate(app.world().resource::<InputFocus>(), NavAction::Next),
        Ok(pause)
    );
    let mut playing = baseline(2, 20.0);
    playing.playback_intent = PlaybackState::Playing;
    playing.player.playback_state = Some(PlaybackState::Playing);
    app.world_mut().get_mut::<RemoteQuickCard>(card).unwrap().snapshot = Some(std::sync::Arc::new(playing));
    super::patch_remote_quick_card(app.world_mut(), card);
    app.world_mut().flush();
    assert_eq!(app.world().resource::<InputFocus>().get(), Some(pause));
    assert_eq!(app.world().resource::<ds::OpenOverlays>().top(), Some(root));
    assert_ne!(
        navigation
            .get(app.world())
            .unwrap()
            .navigate(app.world().resource::<InputFocus>(), NavAction::Previous),
        Ok(play)
    );

    // The same handoff must cross the local wrapper and target its real button,
    // rather than a loading glyph or the wrapper itself.
    let wrappers = [
        bound::<ZoneHeaderPlayBtnPaused>(&mut app),
        bound::<ZoneHeaderPlayBtnPlaying>(&mut app),
    ];
    let [local_play, local_pause] = wrappers.map(|wrapper| {
        app.world()
            .get::<Children>(wrapper)
            .unwrap()
            .iter()
            .find(|child| {
                app.world()
                    .get::<bevy::input_focus::tab_navigation::TabIndex>(*child)
                    .is_some()
            })
            .unwrap()
    });
    app.world_mut()
        .resource_mut::<InputFocus>()
        .set(local_play, FocusCause::Navigated);
    super::metadata::sync_zone_popup_transport(app.world_mut(), "other", PlaybackState::Playing, None);
    assert_eq!(app.world().resource::<InputFocus>().get(), Some(local_pause));
    super::metadata::sync_zone_popup_transport(app.world_mut(), "other", PlaybackState::Paused, None);
    assert_eq!(app.world().resource::<InputFocus>().get(), Some(local_play));
}

#[tokio::test]
async fn zone_popup_retained_hidden_updates_replay_and_withdraw_actual_card_demand() {
    use crate::{invoke_sender::InvokeSender, playback_ingress::interests};
    use lianyin_share::structs::invoke::Ivk;
    async fn receive(rx: &mut tokio::sync::mpsc::Receiver<Ivk>) -> Vec<ZoneTarget> {
        let request = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
            .await
            .unwrap()
            .unwrap();
        let Ivk::SetZoneViewInterests(reply, views) = request else {
            panic!("actual view publisher")
        };
        reply.send(Ok(())).unwrap();
        views.targets
    }
    let mut app = app();
    let (root, opener) = surface(&mut app);
    #[derive(Resource, Default)]
    struct Rosters(usize);
    app.init_resource::<Rosters>()
        .add_observer(|_: On<ZoneListChanged>, mut rosters: ResMut<Rosters>| rosters.0 += 1);
    let roster = app.world_mut().remove_resource::<ZonePopupRoster>().unwrap();
    native::refresh(app.world_mut(), root);
    let mut old_read = app.world_mut().resource_mut::<Tasks>().0.pop().unwrap();
    close(&mut app, root);
    ds::reopen_popover(app.world_mut(), root, opener, false);
    native::refresh(app.world_mut(), root);
    let (old_tx, mut old_rx) = tokio::sync::mpsc::channel(1);
    let old_task = tokio::spawn(old_read.0.take().unwrap()(InvokeSender { ivk_tx: old_tx }));
    let Ivk::GetAllZones(reply) = old_rx.recv().await.unwrap() else {
        panic!("opening roster read")
    };
    reply.send(Ok(vec![])).unwrap();
    old_task.await.unwrap().unwrap().apply(app.world_mut());
    app.world_mut().flush();
    assert_eq!(
        app.world().resource::<Rosters>().0,
        0,
        "the old opening cannot publish its stale roster"
    );
    app.insert_resource(roster);
    native::refresh(app.world_mut(), root);
    app.update();
    app.world_mut().resource_mut::<Tasks>().0.clear();
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let backend_owner = InvokeSender { ivk_tx: tx };
    app.insert_resource(interests::spawn(&tokio::runtime::Handle::current(), &backend_owner));
    crate::ui::zone_view_interests::install(&mut app);
    app.update();
    assert_eq!(receive(&mut rx).await, vec![crate::zone_test_support::target("other")]);
    let slider = bound::<ZonePopupVolumeSlider>(&mut app);
    let before = app.world().get::<SliderValue>(slider).unwrap().0;
    close(&mut app, root);
    assert!(receive(&mut rx).await.is_empty());
    deliver(&mut app, 2, 73.0);
    assert_eq!(app.world().get::<SliderValue>(slider).unwrap().0, before);
    ds::reopen_popover(app.world_mut(), root, opener, false);
    native::refresh(app.world_mut(), root);
    app.update();
    assert_eq!(receive(&mut rx).await, vec![crate::zone_test_support::target("other")]);
    assert_eq!(app.world().get::<SliderValue>(slider).unwrap().0.round(), 73.0);
    assert_eq!(bound::<ZonePopupVolumeSlider>(&mut app), slider);
}

#[tokio::test]
async fn zone_popup_retained_pointer_hide_cancels_seek_and_unsent_volume_then_keyboard_uses_new_entry() {
    use lianyin_share::structs::invoke::{Ivk, PlaybackReceipt};
    let mut app = app();
    let (root, opener) = surface(&mut app);
    let unrelated = app.world_mut().spawn_scene(ds::slider(30.0, 0.0, 100.0)).unwrap().id();
    app.world_mut().entity_mut(unrelated).insert(UiZoneId("other".into()));
    app.world_mut().trigger(ValueChange {
        source: unrelated,
        value: 40.0,
        is_final: true,
    });
    app.world_mut().flush();
    assert!(
        app.world().resource::<Tasks>().0.is_empty(),
        "a different slider cannot enter the Zone seek consumer"
    );
    app.world_mut().despawn(unrelated);
    let slider = bound::<ZonePopupProgressSlider>(&mut app);
    app.world_mut().entity_mut(slider).insert((
        ComputedNode {
            size: Vec2::new(100.0, 20.0),
            inverse_scale_factor: 1.0,
            ..default()
        },
        UiGlobalTransform::default(),
        ComputedUiRenderTargetInfo::default(),
    ));
    let pointer = Pointer::new(
        PointerId::Mouse,
        Location {
            target: NormalizedRenderTarget::None { width: 100, height: 20 },
            position: Vec2::new(10.0, 0.0),
        },
    );
    app.world_mut().trigger(PointerPress {
        entity: slider,
        pointer: pointer.clone(),
        button: PointerButton::Primary,
        hit: HitData::new(slider, 0.0, None, None),
        count: 1,
    });
    app.world_mut().flush();
    app.world_mut().trigger(PointerDragStart {
        entity: slider,
        pointer: pointer.clone(),
        button: PointerButton::Primary,
        hit: HitData::new(slider, 0.0, None, None),
    });
    app.world_mut().flush();
    assert!(
        app.world()
            .resource::<PointerCaptureMap>()
            .is_captured(&PointerId::Mouse)
    );
    assert!(app.world().get::<SliderDragState>(slider).unwrap().dragging);
    deliver(&mut app, 2, 30.0);
    assert!(
        !app.world()
            .resource::<PointerCaptureMap>()
            .is_captured(&PointerId::Mouse),
        "a replacement entry cancels capture"
    );
    assert!(app.world().resource::<Tasks>().0.is_empty());
    app.world_mut().trigger(PointerPress {
        entity: slider,
        pointer: pointer.clone(),
        button: PointerButton::Primary,
        hit: HitData::new(slider, 0.0, None, None),
        count: 1,
    });
    app.world_mut().trigger(PointerDragStart {
        entity: slider,
        pointer: pointer.clone(),
        button: PointerButton::Primary,
        hit: HitData::new(slider, 0.0, None, None),
    });
    app.world_mut().trigger(PointerDrag {
        entity: slider,
        pointer: pointer.clone(),
        button: PointerButton::Primary,
        distance: Vec2::new(15.0, 0.0),
        delta: Vec2::new(15.0, 0.0),
    });
    app.world_mut().flush();
    assert!(
        app.world()
            .resource::<PointerCaptureMap>()
            .is_captured(&PointerId::Mouse)
    );
    let volume = bound::<ZonePopupVolumeSlider>(&mut app);
    app.world_mut().trigger(ValueChange {
        source: volume,
        value: 65.0,
        is_final: false,
    });
    app.world_mut().flush();
    close(&mut app, root);
    app.world_mut().trigger(PointerRelease {
        entity: slider,
        pointer,
        button: PointerButton::Primary,
        hit: HitData::new(slider, 0.0, None, None),
    });
    app.world_mut().flush();
    app.update();
    assert!(
        app.world().resource::<Tasks>().0.is_empty(),
        "cancellation emits no seek"
    );
    assert!(app.world().get::<bevy::ui::Pressed>(slider).is_none());
    assert!(!app.world().get::<SliderDragState>(slider).unwrap().dragging);
    app.add_systems(Update, crate::ui::widget::zone_volume::dispatch_zone_volume);
    app.update();
    assert!(
        app.world().resource::<Tasks>().0.is_empty(),
        "no pending volume is sent"
    );
    assert!(
        !app.world()
            .resource::<PointerCaptureMap>()
            .is_captured(&PointerId::Mouse)
    );
    assert!(!app.world().resource::<ui_widget::DragGuard>().is_dragging());
    deliver(&mut app, 3, 40.0);
    ds::reopen_popover(app.world_mut(), root, opener, false);
    native::refresh(app.world_mut(), root);
    app.update();
    assert!(surface::shown(app.world(), slider), "reopened seek must be shown");
    assert!(
        app.world().get::<InteractionDisabled>(slider).is_none(),
        "fresh observed seek is enabled"
    );
    assert!(
        app.world()
            .resource::<PlayerStateCache>()
            .shared_target_available(&crate::zone_test_support::target("other"))
    );
    app.world_mut().trigger(FocusedInput::new(
        slider,
        KeyboardInput {
            key_code: KeyCode::ArrowRight,
            logical_key: Key::ArrowRight,
            state: ButtonState::Pressed,
            text: None,
            repeat: false,
            window: slider,
        },
        slider,
    ));
    app.world_mut().flush();
    let mut tasks = std::mem::take(&mut app.world_mut().resource_mut::<Tasks>().0);
    assert_eq!(tasks.len(), 1);
    let (tx, mut rx) = tokio::sync::mpsc::channel(2);
    let mut task = tasks.pop().unwrap();
    let work = tokio::spawn(task.0.take().unwrap()(crate::invoke_sender::InvokeSender {
        ivk_tx: tx,
    }));
    let Ivk::Sequenced { request, .. } = rx.recv().await.unwrap() else {
        panic!("ordered playback")
    };
    let Ivk::ControlZonePlayback(reply, command) = *request else {
        panic!("existing target command")
    };
    assert_eq!(command.target, crate::zone_test_support::target("other"));
    let ZoneCommand::Seek { entry, .. } = command.command else {
        panic!("seek")
    };
    assert!(matches!(
        entry,
        lianyin_share::structs::zone_control::ZoneEntryIntent::Queue { input_id: 3, .. }
    ));
    reply
        .send(Ok(PlaybackReceipt::Handled {
            zone_id: "other".into(),
        }))
        .unwrap();
    work.await.unwrap().unwrap();
}
