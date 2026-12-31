//! T2: real settings mount, Invoke submission and UI completion. Only backend
//! replies are supplied here; no database, device or user profile is involved.
use super::*;
use crate::invoke_sender::InvokeSender;
use lianyin_share::structs::{invoke::Ivk, library::LibraryScanPolicy};
use tokio::sync::mpsc;

#[derive(Resource, Default)]
struct Tasks(Vec<AsyncTask>);
#[derive(Resource, Default)]
struct Warnings(usize);

fn app() -> App {
    let mut app = App::new();
    app.add_plugins(MinimalPlugins)
        .insert_resource(crate::i18n::build_i18n("en"))
        .init_resource::<Tasks>()
        .init_resource::<Warnings>()
        .add_observer(|mut event: On<AsyncTask>, mut tasks: ResMut<Tasks>| {
            tasks.0.push(AsyncTask(event.0.take()));
        })
        .add_observer(|_: On<WarningEvent>, mut warnings: ResMut<Warnings>| warnings.0 += 1);
    app
}
fn switch(app: &mut App, setting: Setting) -> Entity {
    app.world_mut()
        .query::<(Entity, &LibrarySettingSwitch)>()
        .iter(app.world())
        .find_map(|(entity, control)| (control.setting == setting).then_some(entity))
        .expect("production settings contain the requested control")
}
fn toggle(app: &mut App, entity: Entity, value: bool) {
    app.world_mut().trigger(ValueChange {
        source: entity,
        value,
        is_final: true,
    });
    app.world_mut().flush();
}
async fn reply(app: &mut App, respond: impl FnOnce(Ivk)) {
    let mut task = app.world_mut().resource_mut::<Tasks>().0.remove(0);
    let (ivk_tx, mut receiver) = mpsc::channel(1);
    let run = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx }));
    respond(receiver.recv().await.unwrap());
    let mut queue = run.await.unwrap().unwrap();
    queue.apply(app.world_mut());
    app.update();
}
fn mount(app: &mut App, shared: bool) -> Entity {
    let mut library = Library::empty("root".into());
    library.private.shared = shared;
    library.private.scan_policy.watch_supported = true;
    let i18n = app.world().resource::<I18n>().clone();
    app.world_mut()
        .spawn(Node::default())
        .with_children(|parent| super::mount(parent, &library, &i18n, None::<()>, None))
        .id()
}

#[test]
fn local_preview_keeps_scan_controls_without_the_saved_share_switch() {
    let mut app = app();
    app.insert_resource(crate::FrontendStartupOptions {
        local_preview: true,
        ..default()
    });
    mount(&mut app, true);
    let world = app.world_mut();
    let settings: Vec<_> = world
        .query::<&LibrarySettingSwitch>()
        .iter(world)
        .map(|s| s.setting)
        .collect();
    assert!(settings.contains(&Setting::Basic));
    assert!(settings.contains(&Setting::Watch));
    assert!(!settings.contains(&Setting::Shared));
}

#[tokio::test]
async fn sharing_confirms_save_uses_current_state_on_reopen_and_keeps_old_value_on_failure() {
    let mut app = app();
    let section = mount(&mut app, false);
    let share = switch(&mut app, Setting::Shared);
    assert!(app.world().get::<Checked>(share).is_none());
    toggle(&mut app, share, true);
    assert!(
        app.world().get::<Checked>(share).is_none(),
        "pending write is not a confirmed setting"
    );
    assert!(app.world().get::<InteractionDisabled>(share).is_some());
    reply(&mut app, |request| {
        let Ivk::UpdateLibraryShared(sender, params) = request else {
            panic!("sharing submission")
        };
        assert_eq!(params.library_id, "root");
        assert!(params.shared);
        sender.send(Ok(())).unwrap();
    })
    .await;
    assert!(app.world().get::<Checked>(share).is_some());
    app.world_mut().entity_mut(section).despawn();
    mount(&mut app, true);
    let reopened = switch(&mut app, Setting::Shared);
    assert!(app.world().get::<Checked>(reopened).is_some());
    toggle(&mut app, reopened, false);
    reply(&mut app, |request| {
        let Ivk::UpdateLibraryShared(sender, params) = request else {
            panic!("sharing submission")
        };
        assert!(!params.shared);
        sender.send(Err(anyhow::anyhow!("fixture write failed"))).unwrap();
    })
    .await;
    assert!(
        app.world().get::<Checked>(reopened).is_some(),
        "failed save retains committed value"
    );
    assert!(app.world().get::<InteractionDisabled>(reopened).is_none());
    assert_eq!(app.world().resource::<Warnings>().0, 1);
}

#[tokio::test]
async fn scan_settings_keep_their_existing_partial_update_contract() {
    use lianyin_share::structs::{library::LibraryRetention, settings::AudioRetention};
    let mut app = app();
    mount(&mut app, false);
    let source = app
        .world_mut()
        .query_filtered::<Entity, With<LibraryPolicySelect>>()
        .single(app.world())
        .unwrap();
    app.world_mut().trigger(SelectChanged {
        source,
        value: "network".into(),
    });
    app.world_mut().flush();
    reply(&mut app, |request| {
        let Ivk::SetLibraryScanPolicy(sender, params) = request else {
            panic!("resource location submission")
        };
        assert_eq!(
            (params.network_mount, params.basic_mode, params.retention),
            (Some(true), None, None)
        );
        sender
            .send(Ok(LibraryScanPolicy {
                network_mount: true,
                basic_mode: true,
                retention: LibraryRetention {
                    inherited: AudioRetention::Save,
                    main_shared: true,
                    ..default()
                },
                ..default()
            }))
            .unwrap();
    })
    .await;
    let quick = switch(&mut app, Setting::Basic);
    assert!(app.world().get::<Checked>(quick).is_some());
    assert_eq!(
        app.world().get::<Select>(source).unwrap().selected.as_deref(),
        Some("network")
    );
    let (retention, options) = app
        .world_mut()
        .query::<(Entity, &ui_widget::SelectOptions)>()
        .iter(app.world())
        .find(|(_, options)| options.0[0].value == "inherit")
        .unwrap();
    assert!(options.0[0].label.contains("Save to main library"));
    let shared_hint = |app: &mut App| {
        app.world_mut()
            .query::<&Text>()
            .iter(app.world())
            .any(|text| text.0.contains("shared with the main library"))
    };
    assert!(shared_hint(&mut app));
    app.world_mut().trigger(SelectChanged {
        source: retention,
        value: "direct".into(),
    });
    app.world_mut().flush();
    reply(&mut app, |request| {
        let Ivk::SetLibraryScanPolicy(sender, params) = request else {
            panic!("root retention submission")
        };
        assert_eq!(
            (params.retention, params.network_mount),
            (Some(Some(AudioRetention::Direct)), None)
        );
        sender
            .send(Ok(LibraryScanPolicy {
                retention: LibraryRetention {
                    selected: Some(AudioRetention::Direct),
                    inherited: AudioRetention::Save,
                    main_shared: true,
                },
                ..default()
            }))
            .unwrap();
    })
    .await;
    assert!(!shared_hint(&mut app));
    for (setting, basic, watch) in [(Setting::Basic, Some(true), None), (Setting::Watch, None, Some(false))] {
        let control = switch(&mut app, setting);
        toggle(&mut app, control, basic.unwrap_or(false));
        reply(&mut app, |request| {
            let Ivk::SetLibraryScanPolicy(sender, params) = request else {
                panic!("scan policy submission")
            };
            assert_eq!((params.basic_mode, params.auto_watch), (basic, watch));
            sender
                .send(Ok(LibraryScanPolicy {
                    basic_mode: true,
                    auto_watch: false,
                    watch_supported: true,
                    ..Default::default()
                }))
                .unwrap();
        })
        .await;
        assert_eq!(app.world().get::<Checked>(control).is_some(), basic.is_some());
    }
}
