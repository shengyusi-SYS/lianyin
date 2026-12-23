//! Startup-only update discovery; no downloading or installing.
use serde::Deserialize;
use std::{collections::HashSet, time::Duration};

use bevy::{
    ecs::world::CommandQueue,
    prelude::*,
    ui::{Checked, InteractionDisabled},
    ui_widgets::{ValueChange, observe},
};
use fluent_bundle::FluentArgs;
use lianyin_share::structs::invoke::{InvokeSenderTrait, SetUpdateCheckEnabledInvoke};
use ui_widget::controls::toast::{ShowToast, ToastContainer, ToastLevel, toast_item_bundle};
use ui_widget::{TapActivate, design_system as ds};

use super::{AsyncTask, DeferredTask};
use crate::{i18n::I18n, lifecycle::GuiLifecycleState};

#[derive(Debug, Deserialize)]
struct Release {
    platform: String,
    architecture: String,
    version: String,
    url: String,
}

#[derive(Deserialize)]
struct UpdateFeed {
    releases: Vec<Release>,
}

fn newer_release(bytes: &[u8], platform: &str, arch: &str, current: &str) -> Option<Release> {
    let feed: UpdateFeed = serde_json::from_slice(bytes).ok()?;
    let current = semver::Version::parse(current).ok()?;
    feed.releases.into_iter().find(|release| {
        release.platform == platform
            && release.architecture == arch
            && semver::Version::parse(&release.version)
                .is_ok_and(|version| version.pre.is_empty() && version.cmp_precedence(&current).is_gt())
            && url::Url::parse(&release.url).is_ok_and(|url| url.scheme() == "https" && url.host_str().is_some())
    })
}

const UPDATE_FEED_URL: &str = "https://lianyin.eztools.fun/updates.json";

#[derive(Resource)]
pub(crate) struct UpdateCheckState {
    enabled: bool,
    saving: bool,
    pending: bool,
    in_flight: bool,
    generation: u64,
    notified_versions: HashSet<String>,
}

impl UpdateCheckState {
    pub(crate) fn new(enabled: bool) -> Self {
        Self {
            enabled,
            saving: false,
            pending: enabled,
            in_flight: false,
            generation: 0,
            notified_versions: Default::default(),
        }
    }
}

pub(crate) struct UpdateCheckPlugin;
impl Plugin for UpdateCheckPlugin {
    fn build(&self, app: &mut App) {
        // The website feed offers full-edition packages only. Leave the saved preference intact.
        if crate::local_preview(app.world()) {
            return;
        }
        app.add_systems(Update, schedule_check.run_if(in_state(GuiLifecycleState::Activated)))
            .add_observer(on_switch_mounted);
    }
}

#[derive(Component)]
struct UpdateCheckSwitch;

pub(crate) fn switch_behavior() -> impl Bundle {
    (UpdateCheckSwitch, observe(on_switch_changed))
}

fn sync_switches(world: &mut World) {
    world
        .run_system_cached(project_switches)
        .expect("update-check plugin installs its state");
}

fn project_switches(
    state: Res<UpdateCheckState>,
    controls: Query<(Entity, Has<Checked>, Has<InteractionDisabled>), With<UpdateCheckSwitch>>,
    mut commands: Commands,
) {
    for (entity, checked, disabled) in &controls {
        if checked != state.enabled {
            if state.enabled {
                commands.entity(entity).insert(Checked);
            } else {
                commands.entity(entity).remove::<Checked>();
            }
        }
        if disabled != state.saving {
            if state.saving {
                commands.entity(entity).insert(InteractionDisabled);
            } else {
                commands.entity(entity).remove::<InteractionDisabled>();
            }
        }
    }
}

fn on_switch_mounted(_: On<Insert<UpdateCheckSwitch>>, mut commands: Commands) {
    commands.queue(sync_switches);
}

fn on_switch_changed(event: On<ValueChange<bool>>, mut state: ResMut<UpdateCheckState>, mut commands: Commands) {
    if state.saving || state.enabled == event.value {
        return;
    }
    let previous = state.enabled;
    let enabled = event.value;
    state.enabled = enabled;
    state.saving = true;
    state.pending = false;
    state.generation += 1;
    commands.queue(sync_switches);
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let saved = ivk
            .set_update_check_enabled(SetUpdateCheckEnabledInvoke { enabled })
            .await;
        let mut queue = CommandQueue::default();
        queue.push(move |world: &mut World| {
            let mut state = world.resource_mut::<UpdateCheckState>();
            state.saving = false;
            match saved {
                Ok(()) => state.pending = enabled,
                Err(_) => {
                    state.enabled = previous;
                    let message = world.resource::<I18n>().t("settings-about-check-update-save-failed");
                    world.trigger(ShowToast::warning(message));
                }
            }
            sync_switches(world);
        });
        Ok(queue)
    }));
}

fn schedule_check(
    mut state: ResMut<UpdateCheckState>,
    containers: Query<Entity, With<ToastContainer>>,
    mut commands: Commands,
) {
    if !state.enabled || state.saving || !state.pending || state.in_flight || containers.single().is_err() {
        return;
    }
    state.pending = false;
    state.in_flight = true;
    let generation = state.generation;
    commands.trigger(AsyncTask::spawn(async move |_| {
        let release = fetch_release().await;
        let mut queue = CommandQueue::default();
        queue.push(move |world: &mut World| finish_check(world, generation, release));
        Ok(queue)
    }));
}

async fn fetch_release() -> Option<Release> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(8))
        .build()
        .ok()?;
    let mut response = client.get(UPDATE_FEED_URL).send().await.ok()?.error_for_status().ok()?;
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if bytes.len() + chunk.len() > 64 * 1024 {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    newer_release(
        &bytes,
        std::env::consts::OS,
        std::env::consts::ARCH,
        lianyin_app_version::APP_VERSION,
    )
}

#[derive(Component)]
struct UpdateNotification;

fn finish_check(world: &mut World, generation: u64, release: Option<Release>) {
    let mut state = world.resource_mut::<UpdateCheckState>();
    state.in_flight = false;
    if !state.enabled || state.saving || state.generation != generation {
        return;
    }
    let Some(release) = release else {
        return;
    };
    if state.notified_versions.contains(&release.version) {
        return;
    }
    let Ok(container) = world.query_filtered::<Entity, With<ToastContainer>>().single(world) else {
        return;
    };
    world
        .resource_mut::<UpdateCheckState>()
        .notified_versions
        .insert(release.version.clone());
    let i18n = world.resource::<I18n>();
    let mut args = FluentArgs::new();
    args.set("version", release.version);
    let message = i18n.t_args("settings-update-available", &args);
    let download = i18n.t("settings-update-download");
    let close = i18n.t("settings-update-dismiss");
    let notification = world
        .spawn((
            toast_item_bundle(&message, &ToastLevel::Info, 0),
            UpdateNotification,
            ChildOf(container),
            crate::ui::layout::OrdinarySkinScope,
        ))
        .id();
    world.entity_mut(notification).with_children(|parent| {
        parent.spawn((
            Node {
                flex_direction: FlexDirection::Column,
                row_gap: Val::Px(4.0),
                column_gap: Val::Px(4.0),
                flex_shrink: 0.0,
                ..default()
            },
            children![
                (
                    ds::labelled_button(download, ds::ButtonKind::Primary, None),
                    observe(
                        move |event: On<TapActivate>,
                              disabled: Query<(), With<InteractionDisabled>>,
                              mut commands: Commands| {
                            let button = event.entity;
                            if disabled.contains(button) {
                                return;
                            }
                            commands.entity(button).insert(InteractionDisabled);
                            let url = release.url.clone();
                            commands.trigger(AsyncTask::spawn(async move |_| {
                                let result = crate::ui::view::privacy_policy::open_public_page(&url);
                                let mut queue = CommandQueue::default();
                                queue.push(move |world: &mut World| {
                                    if result.is_err() {
                                        let message = world.resource::<I18n>().t("settings-about-legal-open-failed");
                                        world.trigger(ShowToast::warning(message));
                                        if let Ok(mut entity) = world.get_entity_mut(button) {
                                            entity.remove::<InteractionDisabled>();
                                        }
                                    } else if world.get_entity(notification).is_ok() {
                                        dismiss_notification(notification, &mut world.commands());
                                    }
                                });
                                Ok(queue)
                            }));
                        }
                    )
                ),
                (
                    ds::labelled_button(close, ds::ButtonKind::Ghost, None),
                    observe(move |_: On<TapActivate>, mut commands: Commands| {
                        dismiss_notification(notification, &mut commands);
                    })
                ),
            ],
        ));
    });
}

fn dismiss_notification(entity: Entity, commands: &mut Commands) {
    commands
        .entity(entity)
        .insert((Visibility::Hidden, InteractionDisabled));
    commands.trigger(DeferredTask::next(move |commands| {
        commands.entity(entity).try_despawn();
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    const FEED: &[u8] = br#"{"releases":[
        {"platform":"windows","architecture":"x86_64","version":"0.10.0","url":"https://downloads.lianyin.eztools.fun/new.exe"},
        {"platform":"android","architecture":"aarch64","version":"0.3.0","url":"https://downloads.lianyin.eztools.fun/new.apk"}
    ]}"#;

    #[test]
    fn update_feed_selects_newer_version_for_exact_platform_and_architecture() {
        let release = newer_release(FEED, "windows", "x86_64", "0.9.0").expect("new Windows version");
        assert_eq!(release.version, "0.10.0");
        assert_eq!(release.url, "https://downloads.lianyin.eztools.fun/new.exe");
        assert!(newer_release(FEED, "windows", "aarch64", "0.1.0").is_none());
        assert!(newer_release(FEED, "linux", "x86_64", "0.1.0").is_none());
        assert!(newer_release(FEED, "windows", "x86_64", "0.10.0").is_none());
        assert!(newer_release(FEED, "windows", "x86_64", "0.11.0").is_none());
    }

    #[test]
    fn update_feed_ignores_invalid_and_preview_releases() {
        for payload in [b"not json".as_slice(), br#"{"releases":[]}"#,
            br#"{"releases":[{"platform":"windows","architecture":"x86_64","version":"1.0.0-beta.1","url":"https://downloads.lianyin.eztools.fun/new.exe"}]}"#] {
            assert!(newer_release(payload, "windows", "x86_64", "0.1.0").is_none());
        }
    }
    #[derive(Resource, Default)]
    struct CapturedTasks(Vec<AsyncTask>);

    fn test_app(enabled: bool) -> App {
        test_app_for_edition(enabled, false)
    }

    fn test_app_for_edition(enabled: bool, local_preview: bool) -> App {
        let mut app = App::new();
        app.add_plugins(bevy::state::app::StatesPlugin)
            .insert_state(GuiLifecycleState::StartupPending)
            .insert_resource(crate::FrontendStartupOptions {
                local_preview,
                ..default()
            })
            .insert_resource(UpdateCheckState::new(enabled))
            .insert_resource(crate::i18n::build_i18n("en"))
            .init_resource::<CapturedTasks>()
            .add_plugins(UpdateCheckPlugin)
            .add_observer(|mut event: On<AsyncTask>, mut captured: ResMut<CapturedTasks>| {
                captured.0.push(AsyncTask(event.0.take()));
            });
        app.world_mut().spawn(ToastContainer);
        app
    }

    fn activate(app: &mut App) {
        app.world_mut()
            .resource_mut::<NextState<GuiLifecycleState>>()
            .set(GuiLifecycleState::Activated);
        app.update();
    }

    fn toggle(app: &mut App, enabled: bool) {
        let entity = app
            .world_mut()
            .query_filtered::<Entity, With<UpdateCheckSwitch>>()
            .single(app.world())
            .unwrap();
        app.world_mut().entity_mut(entity).trigger(|source| ValueChange {
            source,
            value: enabled,
            is_final: true,
        });
        app.world_mut().flush();
    }

    fn complete_save(app: &mut App, expected: bool, success: bool) {
        use lianyin_share::structs::invoke::Ivk;
        let task = app
            .world_mut()
            .resource_mut::<CapturedTasks>()
            .0
            .pop()
            .unwrap()
            .0
            .unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let (ivk_tx, mut rx) = tokio::sync::mpsc::channel(1);
        let mut queue = runtime.block_on(async {
            let (queue, ()) = tokio::join!(task(crate::invoke_sender::InvokeSender { ivk_tx }), async {
                match rx.recv().await.unwrap() {
                    Ivk::SetUpdateCheckEnabled(reply, params) => {
                        assert_eq!(params.enabled, expected);
                        reply
                            .send(if success {
                                Ok(())
                            } else {
                                Err(anyhow::anyhow!("synthetic save failure"))
                            })
                            .unwrap();
                    }
                    _ => panic!("expected narrow update setting write"),
                }
            });
            queue.unwrap()
        });
        queue.apply(app.world_mut());
    }

    #[test]
    fn local_preview_ignores_full_edition_update_preference() {
        let mut app = test_app_for_edition(true, true);
        activate(&mut app);
        assert!(app.world().resource::<CapturedTasks>().0.is_empty());
    }

    #[test]
    fn startup_check_waits_for_activation_and_runs_once_without_blocking_updates() {
        let mut app = test_app(true);
        app.update();
        assert!(app.world().resource::<CapturedTasks>().0.is_empty());
        activate(&mut app);
        assert_eq!(app.world().resource::<CapturedTasks>().0.len(), 1);
        for _ in 0..3 {
            app.update();
        }
        assert_eq!(app.world().resource::<CapturedTasks>().0.len(), 1);
        finish_check(app.world_mut(), 0, None);
        app.update();
        assert_eq!(
            app.world().resource::<CapturedTasks>().0.len(),
            1,
            "failure must not retry"
        );
    }

    #[test]
    fn switch_saves_choice_checks_on_enable_and_rolls_back_failed_save() {
        let mut app = test_app(false);
        let i18n = app.world().resource::<I18n>().clone();
        app.world_mut().spawn(ui_widget::design_system::switch_control(
            i18n.t("settings-about-check-update"),
            switch_behavior(),
        ));
        app.update();
        activate(&mut app);
        assert!(app.world().resource::<CapturedTasks>().0.is_empty());
        let switch = app
            .world_mut()
            .query_filtered::<Entity, With<UpdateCheckSwitch>>()
            .single(app.world())
            .unwrap();
        assert!(!app.world().entity(switch).contains::<Checked>());
        toggle(&mut app, true);
        assert!(app.world().entity(switch).contains::<InteractionDisabled>());
        complete_save(&mut app, true, true);
        app.update();
        assert!(app.world().entity(switch).contains::<Checked>());
        assert!(!app.world().entity(switch).contains::<InteractionDisabled>());
        assert_eq!(
            app.world().resource::<CapturedTasks>().0.len(),
            1,
            "enabling schedules a check"
        );
        toggle(&mut app, false);
        complete_save(&mut app, false, false);
        assert!(
            app.world().entity(switch).contains::<Checked>(),
            "failed save restores confirmed choice"
        );
    }

    #[test]
    fn disabling_during_request_discards_response_and_reenable_waits_for_it() {
        let mut app = test_app(true);
        let i18n = app.world().resource::<I18n>().clone();
        app.world_mut().spawn(ui_widget::design_system::switch_control(
            i18n.t("settings-about-check-update"),
            switch_behavior(),
        ));
        app.update();
        activate(&mut app);
        toggle(&mut app, false);
        complete_save(&mut app, false, true);
        toggle(&mut app, true);
        complete_save(&mut app, true, true);
        app.update();
        assert_eq!(
            app.world().resource::<CapturedTasks>().0.len(),
            1,
            "single network request at a time"
        );
        finish_check(app.world_mut(), 0, newer_release(FEED, "windows", "x86_64", "0.1.0"));
        assert_eq!(
            app.world_mut()
                .query_filtered::<Entity, With<UpdateNotification>>()
                .iter(app.world())
                .count(),
            0
        );
        app.update();
        assert_eq!(
            app.world().resource::<CapturedTasks>().0.len(),
            2,
            "enabled choice starts fresh after old request ends"
        );
    }

    #[test]
    fn newer_version_creates_one_actionable_notification_per_run() {
        let mut app = test_app(true);
        app.update();
        finish_check(app.world_mut(), 0, newer_release(FEED, "windows", "x86_64", "0.1.0"));
        let notification = app
            .world_mut()
            .query_filtered::<Entity, With<UpdateNotification>>()
            .single(app.world())
            .unwrap();
        let labels: Vec<_> = app
            .world_mut()
            .query::<&Text>()
            .iter(app.world())
            .map(|text| text.0.clone())
            .collect();
        assert!(labels.iter().any(|text| text.contains("0.10.0")));
        assert!(labels.iter().any(|text| text == "Download"));
        assert!(labels.iter().any(|text| text == "Dismiss"));
        let dismiss = app
            .world_mut()
            .query::<(&Text, &ChildOf)>()
            .iter(app.world())
            .find(|(text, _)| text.0 == "Dismiss")
            .unwrap()
            .1
            .parent();
        app.world_mut().trigger(TapActivate { entity: dismiss });
        app.world_mut().flush();
        assert_eq!(app.world().get::<Visibility>(notification), Some(&Visibility::Hidden));
        finish_check(app.world_mut(), 0, newer_release(FEED, "windows", "x86_64", "0.1.0"));
        assert_eq!(
            app.world_mut()
                .query_filtered::<Entity, With<UpdateNotification>>()
                .iter(app.world())
                .count(),
            1
        );
    }
}
