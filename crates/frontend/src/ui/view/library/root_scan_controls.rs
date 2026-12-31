//! Per-root scan actions consume the backend activity; counts retain their existing projection.
use std::collections::HashSet;

use bevy::{ecs::world::CommandQueue, prelude::*, ui::InteractionDisabled, ui_widgets::observe};
use lianyin_share::structs::{
    invoke::{
        GetRootScanStatusInvoke, InvokeSenderTrait, LibraryScanSubmission, RescanLibraryInvoke, StopRootScanInvoke,
    },
    library::{RootScanPhase, RootScanStatus, RootScanStopReturn},
};

use super::tab_handlers::{refresh_scan_buttons, update_root_stats};
use crate::{
    i18n::I18n,
    plugin::AsyncTask,
    ui::ui_event::{LibraryScrapeStatsProgressEvent, RootScanActivityChanged, WarningEvent},
};

#[derive(Component)]
pub(super) struct RootScanButton {
    library_id: String,
    submitting: bool,
    stopping: bool,
    status: Option<RootScanStatus>,
    accepted_activity: Option<String>,
    dirty: bool,
    reading: bool,
    read_error: bool,
    generation: u64,
}

pub(crate) fn button(library_id: String, i18n: &I18n) -> impl Bundle {
    (
        ui_widget::design_system::labelled_button(
            i18n.t("library-dialog-rescan"),
            ui_widget::design_system::ButtonKind::Secondary,
            None,
        ),
        // Reserve the row without briefly offering a scan that may already be running.
        Visibility::Hidden,
        InteractionDisabled,
        (
            RootScanButton {
                library_id,
                submitting: false,
                stopping: false,
                status: None,
                accepted_activity: None,
                dirty: true,
                reading: false,
                read_error: false,
                generation: 0,
            },
            observe(on_update),
        ),
    )
}

impl RootScanButton {
    fn invalidate(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.dirty = true;
    }

    fn stoppable_activity(&self) -> Option<&str> {
        self.status
            .as_ref()
            .and_then(|status| status.activity.as_ref())
            .filter(|activity| activity.phase == RootScanPhase::Enumerating)
            .map(|activity| activity.activity_id.as_str())
            .or(self.accepted_activity.as_deref())
    }
}

pub(crate) fn forget_library_targets(world: &mut World, library_ids: &HashSet<String>) {
    let buttons: Vec<_> = world
        .query::<(Entity, &RootScanButton)>()
        .iter(world)
        .filter_map(|(entity, button)| library_ids.contains(&button.library_id).then_some(entity))
        .collect();
    for entity in buttons {
        world
            .entity_mut(entity)
            .remove::<RootScanButton>()
            .insert(InteractionDisabled);
    }
    if let Some(mut cache) = world.get_resource_mut::<super::tab_handlers::RootLibraryStatsCache>() {
        cache.0.retain(|id, _| !library_ids.contains(id));
    }
    refresh_scan_buttons(world);
}

pub(super) fn on_activity_changed(event: On<RootScanActivityChanged>, mut buttons: Query<&mut RootScanButton>) {
    for mut button in &mut buttons {
        if button.library_id == event.0 {
            button.invalidate();
        }
    }
}

pub(super) fn on_progress(event: On<LibraryScrapeStatsProgressEvent>, mut buttons: Query<&mut RootScanButton>) {
    if !event.0.is_complete {
        return;
    }
    for mut button in &mut buttons {
        if button.library_id == event.0.snapshot.root_library_id {
            button.invalidate();
        }
    }
}

pub(super) fn read_status(mut buttons: Query<(Entity, &mut RootScanButton)>, mut commands: Commands) {
    for (entity, mut button) in &mut buttons {
        if !button.dirty || button.reading || button.submitting {
            continue;
        }
        button.dirty = false;
        button.reading = true;
        let generation = button.generation;
        let library_id = button.library_id.clone();
        commands.trigger(AsyncTask::spawn(async move |ivk| {
            let result = ivk
                .get_root_scan_status(GetRootScanStatusInvoke {
                    library_id: library_id.clone(),
                })
                .await;
            let mut queue = CommandQueue::default();
            queue.push(move |world: &mut World| {
                let Some(mut button) = world.get_mut::<RootScanButton>(entity) else {
                    return;
                };
                if button.library_id != library_id {
                    return;
                }
                button.reading = false;
                if button.generation != generation {
                    button.dirty = true;
                    return;
                }
                match result {
                    Ok(status) => {
                        button.read_error = false;
                        button.accepted_activity = None;
                        button.status = Some(status.clone());
                        drop(button);
                        update_root_stats(world, status.snapshot);
                    }
                    Err(error) => {
                        button.read_error = true;
                        tracing::warn!(%error, "root activity status unavailable");
                        world.commands().trigger(WarningEvent {
                            i18n_key: "library-scan-status-failed".into(),
                            args: default(),
                        });
                    }
                }
            });
            Ok(queue)
        }));
    }
}

pub(super) fn sync(
    mut buttons: Query<(Entity, &RootScanButton, Has<InteractionDisabled>, &mut Visibility), Changed<RootScanButton>>,
    i18n: Res<I18n>,
    mut commands: Commands,
) {
    for (entity, button, disabled, mut visibility) in &mut buttons {
        if button.status.is_none() && button.accepted_activity.is_none() && !button.read_error {
            continue;
        }
        visibility.set_if_neq(Visibility::Inherited);
        let activity = button.status.as_ref().and_then(|status| status.activity.as_ref());
        let stopping = button.stopping || activity.is_some_and(|activity| activity.phase == RootScanPhase::Stopping);
        let label = if button.read_error && !button.submitting {
            "library-scan-status-retry"
        } else if stopping {
            "library-scan-stopping"
        } else if button.stoppable_activity().is_some() {
            "library-scan-stop"
        } else if activity.is_some_and(|activity| activity.scan_stopped && activity.phase == RootScanPhase::Scraping) {
            "library-scan-stopped-processing"
        } else if activity.is_some_and(|activity| activity.scan_failure.is_some()) {
            "library-scan-failed"
        } else if button
            .status
            .as_ref()
            .is_some_and(|status| !status.snapshot.can_manual_scan)
            || button.submitting
        {
            "catalog-update-scan-active"
        } else if activity.is_some_and(|activity| activity.scan_stopped) {
            "library-scan-stopped-rescan"
        } else {
            "library-dialog-rescan"
        };
        let label = i18n.t(label);
        commands.queue(move |world: &mut World| ui_widget::design_system::set_button_caption(world, entity, label));
        let busy = button.submitting
            || if button.read_error {
                button.dirty || button.reading
            } else {
                stopping
                    || button.stoppable_activity().is_none()
                        && button
                            .status
                            .as_ref()
                            .is_some_and(|status| !status.snapshot.can_manual_scan)
            };
        if busy != disabled {
            if busy {
                commands.entity(entity).try_insert(InteractionDisabled);
            } else {
                commands.entity(entity).try_remove::<InteractionDisabled>();
            }
        }
    }
}

fn on_update(event: On<ui_widget::TapActivate>, mut buttons: Query<&mut RootScanButton>, mut commands: Commands) {
    let Ok(mut button) = buttons.get_mut(event.entity) else {
        return;
    };
    if button.submitting || button.stopping {
        return;
    }
    if button.read_error {
        button.invalidate();
        return;
    }
    let activity_id = button.stoppable_activity().map(str::to_owned);
    if activity_id.is_none()
        && !button
            .status
            .as_ref()
            .is_some_and(|status| status.snapshot.can_manual_scan)
    {
        return;
    }
    button.submitting = true;
    button.stopping = activity_id.is_some();
    button.invalidate();
    let generation = button.generation;
    let entity = event.entity;
    let library_id = button.library_id.clone();
    commands.entity(entity).insert(InteractionDisabled);
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let result = if let Some(activity_id) = activity_id {
            ivk.stop_root_scan(StopRootScanInvoke {
                library_id: library_id.clone(),
                activity_id,
            })
            .await
            .map(|result| (None, Some(result)))
        } else {
            ivk.rescan_library(RescanLibraryInvoke { id: library_id.clone() })
                .await
                .map(|result| (Some(result), None))
        };
        let mut queue = CommandQueue::default();
        queue.push(move |world: &mut World| {
            let Some(mut button) = world.get_mut::<RootScanButton>(entity) else {
                return;
            };
            if button.library_id != library_id {
                return;
            }
            button.submitting = false;
            button.stopping = false;
            let stale = button.generation != generation;
            button.invalidate();
            if stale {
                return;
            }
            match result {
                Ok((Some(LibraryScanSubmission::Local { activity_id }), _)) => {
                    if let Some(status) = &mut button.status {
                        status.activity = None;
                        status.snapshot.is_busy = true;
                        status.snapshot.can_manual_scan = false;
                    }
                    button.accepted_activity = Some(activity_id);
                }
                Ok((
                    _,
                    Some(RootScanStopReturn::Stopping(activity) | RootScanStopReturn::EnumerationFinished(activity)),
                )) => {
                    button.accepted_activity = None;
                    if let Some(status) = &mut button.status {
                        status.activity = Some(activity);
                    }
                }
                Ok((_, Some(RootScanStopReturn::Rejected(_)))) => {
                    button.accepted_activity = None;
                    button.status = None;
                }
                Ok(_) => {}
                Err(error) => {
                    button.read_error = true;
                    tracing::warn!(%error, "root library action failed; rechecking activity");
                    world.commands().trigger(WarningEvent {
                        i18n_key: "library-update-failed".into(),
                        args: default(),
                    });
                }
            }
        });
        Ok(queue)
    }));
}

#[cfg(test)]
mod tests {
    use super::super::tab_handlers::RootLibraryStatsCache;
    use super::*;
    use crate::{
        invoke_sender::InvokeSender,
        plugin::svg_icon::{Icons, ResSvgIcons},
        ui::{
            popup::PopupLayer,
            ui_event::{CatalogScopeChanged, OpenLocalLibraryActionsDialog},
        },
    };
    use bevy::asset::{AssetApp, AssetPlugin};
    use lianyin_share::structs::{
        emit::{CatalogScopeChangedMsg, LibraryScrapeStatsProgressMsg},
        invoke::Ivk,
        library::{Library, RootLibraryScrapeStatsSnapshot, RootScanActivity, RootScanOrigin},
    };

    #[derive(Resource, Default)]
    struct Signals {
        tasks: Vec<AsyncTask>,
        warnings: usize,
    }

    fn app() -> App {
        // T2: real management entry, controls, Invoke/CQ and activity/progress
        // consumers. Pure state tests cannot catch misrouted root identities.
        let mut app = App::new();
        app.add_plugins((
            MinimalPlugins,
            AssetPlugin::default(),
            bevy::scene::ScenePlugin,
            bevy::input_focus::InputFocusPlugin,
            ui_widget::DialogPlugin,
            ui_widget::design_system::OverlayPlugin,
            crate::ui::widget::catalog_update_dialog::CatalogUpdateDialogPlugin,
        ))
        .init_asset::<bevy_resvg::prelude::SvgAsset>()
        .insert_resource(crate::i18n::build_i18n("en"))
        .init_resource::<RootLibraryStatsCache>()
        .init_resource::<Signals>()
        .add_systems(Update, (read_status, sync))
        .add_observer(on_activity_changed)
        .add_observer(on_progress)
        .add_observer(super::super::tab_handlers::on_open_local_library_actions_dialog)
        .add_observer(|mut event: On<AsyncTask>, mut signals: ResMut<Signals>| {
            signals.tasks.push(AsyncTask(event.0.take()))
        })
        .add_observer(|_: On<WarningEvent>, mut signals: ResMut<Signals>| signals.warnings += 1);
        let icons = Icons::new(app.world().resource::<AssetServer>().clone());
        app.insert_resource(ResSvgIcons { icons });
        app.world_mut().spawn(PopupLayer);
        app
    }

    fn open(app: &mut App) {
        app.world_mut().trigger(OpenLocalLibraryActionsDialog {
            opener: Entity::PLACEHOLDER,
            library_id: "selected-root".into(),
            library_name: "Selected library".into(),
            fallback_music_count: 0,
            source: None,
        });
        app.update();
    }

    fn take_task(app: &mut App) -> AsyncTask {
        let mut tasks = std::mem::take(&mut app.world_mut().resource_mut::<Signals>().tasks);
        assert_eq!(
            tasks.len(),
            1,
            "one target read/action, with no all-root statistics dependency"
        );
        tasks.pop().unwrap()
    }

    async fn apply_library_read(app: &mut App, mut task: AsyncTask, libraries: Vec<Library>) {
        let (ivk_tx, mut rx) = tokio::sync::mpsc::channel(1);
        let responder = tokio::spawn(async move {
            let Some(Ivk::GetLibrary(reply, request)) = rx.recv().await else {
                panic!("read saved library")
            };
            assert_eq!(request.ids, Some(vec!["selected-root".into()]));
            reply.send(Ok(libraries)).unwrap();
            assert!(rx.recv().await.is_none(), "one-root dialog must not query all roots");
        });
        let mut queue = task.0.take().unwrap()(InvokeSender { ivk_tx }).await.unwrap();
        responder.await.unwrap();
        queue.apply(app.world_mut());
    }

    fn status(phase: Option<RootScanPhase>, stopped: bool, count: u64) -> RootScanStatus {
        RootScanStatus {
            snapshot: RootLibraryScrapeStatsSnapshot {
                root_library_id: "selected-root".into(),
                total_count: count,
                is_busy: phase.is_some_and(|phase| phase != RootScanPhase::Finished),
                can_manual_scan: phase.is_none_or(|phase| phase == RootScanPhase::Finished),
                ..default()
            },
            activity: phase.map(|phase| RootScanActivity {
                activity_id: "scan-a".into(),
                origin: RootScanOrigin::AcceptedScan,
                phase,
                scan_stopped: stopped,
                scan_failure: None,
                result: None,
            }),
        }
    }

    async fn apply_status(app: &mut App, mut task: AsyncTask, result: anyhow::Result<RootScanStatus>) {
        let (ivk_tx, mut rx) = tokio::sync::mpsc::channel(1);
        let responder = tokio::spawn(async move {
            let Some(Ivk::GetRootScanStatus(reply, request)) = rx.recv().await else {
                panic!("read only selected root status")
            };
            assert_eq!(request.library_id, "selected-root");
            reply.send(result).unwrap();
        });
        let mut queue = task.0.take().unwrap()(InvokeSender { ivk_tx }).await.unwrap();
        responder.await.unwrap();
        queue.apply(app.world_mut());
    }

    fn button_entity(app: &mut App) -> Entity {
        app.world_mut()
            .query_filtered::<Entity, With<RootScanButton>>()
            .single(app.world())
            .unwrap()
    }

    fn button_text(app: &App, entity: Entity) -> String {
        app.world()
            .get::<Children>(entity)
            .unwrap()
            .iter()
            .find_map(|child| app.world().get::<Text>(child).map(|text| text.0.clone()))
            .unwrap()
    }

    #[tokio::test]
    async fn root_dialog_update_targets_only_selected_root_retries_failure_and_follows_progress() {
        let mut app = app();
        app.world_mut().resource_mut::<RootLibraryStatsCache>().0.insert(
            "other-root".into(),
            RootLibraryScrapeStatsSnapshot {
                root_library_id: "other-root".into(),
                can_manual_scan: true,
                ..default()
            },
        );
        open(&mut app);
        let task = take_task(&mut app);
        apply_library_read(&mut app, task, vec![Library::empty("selected-root".into())]).await;
        let entity = button_entity(&mut app);
        assert_eq!(
            app.world().get::<Visibility>(entity),
            Some(&Visibility::Hidden),
            "the dialog cannot yet know whether this root can start or stop a scan"
        );
        app.update();
        let task = take_task(&mut app);
        assert_eq!(app.world().get::<Visibility>(entity), Some(&Visibility::Hidden));
        assert_eq!(
            button_text(&app, entity),
            "Scan again",
            "a pending read is not an error"
        );
        apply_status(&mut app, task, Ok(status(None, false, 0))).await;
        app.update();
        assert_eq!(app.world().get::<Visibility>(entity), Some(&Visibility::Inherited));
        assert_eq!(button_text(&app, entity), "Scan again");
        assert!(app.world().get::<InteractionDisabled>(entity).is_none());
        for accepted in [false, true] {
            app.world_mut().trigger(ui_widget::TapActivate { entity });
            app.world_mut().trigger(ui_widget::TapActivate { entity });
            app.world_mut().flush();
            let mut task = take_task(&mut app);
            let (ivk_tx, mut rx) = tokio::sync::mpsc::channel(1);
            let responder = tokio::spawn(async move {
                let Some(Ivk::RescanLibrary(reply, request)) = rx.recv().await else {
                    panic!("single-root scan")
                };
                assert_eq!(request.id, "selected-root");
                if accepted {
                    reply
                        .send(Ok(LibraryScanSubmission::Local {
                            activity_id: "scan-a".into(),
                        }))
                        .unwrap();
                } else {
                    reply.send(Err(anyhow::anyhow!("fixture admission failure"))).unwrap();
                }
            });
            let mut queue = task.0.take().unwrap()(InvokeSender { ivk_tx }).await.unwrap();
            responder.await.unwrap();
            queue.apply(app.world_mut());
            if !accepted {
                app.update();
                let task = take_task(&mut app);
                apply_status(&mut app, task, Ok(status(None, false, 0))).await;
                app.update();
                assert!(app.world().get::<InteractionDisabled>(entity).is_none());
            }
        }
        // No first batch/status reread is needed to stop the accepted identity.
        app.world_mut().trigger(ui_widget::TapActivate { entity });
        app.world_mut().trigger(ui_widget::TapActivate { entity });
        app.world_mut().flush();
        let mut task = take_task(&mut app);
        let (ivk_tx, mut rx) = tokio::sync::mpsc::channel(1);
        let responder = tokio::spawn(async move {
            let Some(Ivk::StopRootScan(reply, request)) = rx.recv().await else {
                panic!("stop accepted scan before first batch")
            };
            assert_eq!(request.library_id, "selected-root");
            assert_eq!(request.activity_id, "scan-a");
            reply
                .send(Ok(RootScanStopReturn::Stopping(
                    status(Some(RootScanPhase::Stopping), false, 0).activity.unwrap(),
                )))
                .unwrap();
        });
        let mut queue = task.0.take().unwrap()(InvokeSender { ivk_tx }).await.unwrap();
        responder.await.unwrap();
        queue.apply(app.world_mut());
        app.update();
        assert_eq!(button_text(&app, entity), "Stopping…");
        assert!(app.world().get::<InteractionDisabled>(entity).is_some());
        let task = take_task(&mut app);
        apply_status(&mut app, task, Ok(status(Some(RootScanPhase::Scraping), true, 42))).await;
        app.update();
        assert_eq!(button_text(&app, entity), "Scan stopped · Processing metadata");
        app.world_mut().trigger(RootScanActivityChanged("other-root".into()));
        app.update();
        assert!(app.world().resource::<Signals>().tasks.is_empty());
        app.world_mut()
            .trigger(LibraryScrapeStatsProgressEvent(LibraryScrapeStatsProgressMsg {
                snapshot: status(Some(RootScanPhase::Finished), true, 42).snapshot,
                is_complete: true,
            }));
        app.update();
        let task = take_task(&mut app);
        apply_status(&mut app, task, Ok(status(Some(RootScanPhase::Finished), true, 42))).await;
        app.update();
        assert!(app.world().get::<InteractionDisabled>(entity).is_none());
        assert_eq!(button_text(&app, entity), "Scan stopped · Scan again");
        assert!(app.world().resource::<RootLibraryStatsCache>().0["other-root"].can_manual_scan);
        assert_eq!(
            app.world().resource::<RootLibraryStatsCache>().0["selected-root"].total_count,
            42
        );
        assert_eq!(app.world().resource::<Signals>().warnings, 1);
    }

    #[tokio::test]
    async fn root_dialog_failed_initial_read_offers_retry_without_starting_a_scan() {
        let mut app = app();
        open(&mut app);
        let task = take_task(&mut app);
        apply_library_read(&mut app, task, vec![Library::empty("selected-root".into())]).await;
        app.update();
        let entity = button_entity(&mut app);
        let task = take_task(&mut app);
        apply_status(&mut app, task, Err(anyhow::anyhow!("status unavailable"))).await;
        app.update();
        assert_eq!(app.world().get::<Visibility>(entity), Some(&Visibility::Inherited));
        assert_eq!(button_text(&app, entity), "Reload scan status");
        assert!(app.world().get::<InteractionDisabled>(entity).is_none());
        app.world_mut().trigger(ui_widget::TapActivate { entity });
        app.update();
        let task = take_task(&mut app);
        apply_status(&mut app, task, Ok(status(None, false, 0))).await;
        app.update();
        assert_eq!(button_text(&app, entity), "Scan again");
        assert!(app.world().get::<InteractionDisabled>(entity).is_none());
    }

    #[tokio::test]
    async fn root_dialog_new_activity_notification_fences_an_older_status_reply() {
        let mut app = app();
        open(&mut app);
        let task = take_task(&mut app);
        apply_library_read(&mut app, task, vec![Library::empty("selected-root".into())]).await;
        app.update();
        let task = take_task(&mut app);
        app.world_mut().trigger(RootScanActivityChanged("selected-root".into()));
        apply_status(&mut app, task, Ok(status(Some(RootScanPhase::Enumerating), false, 1))).await;
        app.update();
        let task = take_task(&mut app);
        let mut current = status(Some(RootScanPhase::Enumerating), false, 2);
        current.activity.as_mut().unwrap().activity_id = "scan-b".into();
        apply_status(&mut app, task, Ok(current)).await;
        app.update();
        let entity = button_entity(&mut app);
        assert_eq!(app.world().get::<Visibility>(entity), Some(&Visibility::Inherited));
        assert_eq!(button_text(&app, entity), "Stop scan");
        assert_eq!(
            app.world().get::<RootScanButton>(entity).unwrap().stoppable_activity(),
            Some("scan-b")
        );
        assert_eq!(
            app.world().resource::<RootLibraryStatsCache>().0["selected-root"].total_count,
            2
        );
        app.world_mut().trigger(ui_widget::TapActivate { entity });
        app.world_mut().flush();
        let mut task = take_task(&mut app);
        let (ivk_tx, mut rx) = tokio::sync::mpsc::channel(1);
        let responder = tokio::spawn(async move {
            let Some(Ivk::StopRootScan(reply, request)) = rx.recv().await else {
                panic!("stop current root")
            };
            assert_eq!(request.activity_id, "scan-b");
            let mut stopped = status(Some(RootScanPhase::Stopping), false, 0).activity.unwrap();
            stopped.activity_id = request.activity_id;
            reply.send(Ok(RootScanStopReturn::Stopping(stopped))).unwrap();
        });
        let mut reply = task.0.take().unwrap()(InvokeSender { ivk_tx }).await.unwrap();
        responder.await.unwrap();
        app.world_mut().trigger(RootScanActivityChanged("selected-root".into()));
        reply.apply(app.world_mut());
        assert_eq!(
            app.world().get::<RootScanButton>(entity).unwrap().stoppable_activity(),
            Some("scan-b"),
            "a stale stop reply leaves the last accepted snapshot until requery"
        );
        app.update();
        let refresh = take_task(&mut app);
        let mut current = status(Some(RootScanPhase::Enumerating), false, 3);
        current.activity.as_mut().unwrap().activity_id = "scan-c".into();
        apply_status(&mut app, refresh, Ok(current)).await;
        assert_eq!(
            app.world().get::<RootScanButton>(entity).unwrap().stoppable_activity(),
            Some("scan-c")
        );
    }

    #[tokio::test]
    async fn root_dialog_committed_removal_fences_pending_open_without_secondary_reads() {
        let mut app = app();
        open(&mut app);
        let old = take_task(&mut app);
        app.world_mut()
            .trigger(CatalogScopeChanged(CatalogScopeChangedMsg::default()));
        app.update();
        assert!(
            app.world().resource::<Signals>().tasks.is_empty(),
            "ordinary member changes do not requery management windows"
        );
        app.world_mut().trigger(CatalogScopeChanged(CatalogScopeChangedMsg {
            removed_library_ids: vec!["selected-root".into()],
            ..default()
        }));
        app.update();
        assert!(
            app.world().resource::<Signals>().tasks.is_empty(),
            "committed removal is already authoritative"
        );
        apply_library_read(&mut app, old, vec![Library::empty("selected-root".into())]).await;
        assert!(
            app.world_mut()
                .query_filtered::<Entity, With<RootScanButton>>()
                .iter(app.world())
                .next()
                .is_none()
        );
        assert!(
            app.world()
                .resource::<ui_widget::design_system::OpenOverlays>()
                .top()
                .is_none()
        );
    }

    #[tokio::test]
    async fn root_dialog_default_cleanup_pushes_data_settings_and_back_keeps_library_history() {
        use crate::router_setup::{
            PageArgs, PageNavigationState, R_LIBRARY, R_SETTINGS_DATA,
            test_support::{TestNavigationPlugin, push_page_fixture, settle_navigation},
            with_page_navigation,
        };
        let mut app = app();
        // The real router layout supplies PopupLayer; keep the hand-built layer
        // only in tests that do not install navigation.
        let standalone_layer = app
            .world_mut()
            .query_filtered::<Entity, With<PopupLayer>>()
            .single(app.world())
            .unwrap();
        app.world_mut().entity_mut(standalone_layer).despawn();
        app.add_plugins(TestNavigationPlugin);
        app.update();
        push_page_fixture(app.world_mut(), R_LIBRARY, PageArgs::new());
        settle_navigation(&mut app);
        assert_eq!(
            app.world_mut()
                .query_filtered::<Entity, With<PopupLayer>>()
                .iter(app.world())
                .count(),
            1
        );
        open(&mut app);
        let task = take_task(&mut app);
        let mut library = Library::empty("selected-root".into());
        library.private.is_default = true;
        apply_library_read(&mut app, task, vec![library]).await;
        app.update();
        let clean = app
            .world_mut()
            .query::<(Entity, &Name)>()
            .iter(app.world())
            .find_map(|(entity, name)| (name.as_str() == "library_clean_data").then_some(entity))
            .unwrap();
        app.world_mut().trigger(ui_widget::TapActivate { entity: clean });
        settle_navigation(&mut app);
        assert_eq!(
            app.world()
                .resource::<PageNavigationState>()
                .current()
                .unwrap()
                .route_id,
            R_SETTINGS_DATA
        );
        assert!(
            app.world()
                .resource::<ui_widget::design_system::OpenOverlays>()
                .top()
                .is_none()
        );
        assert!(with_page_navigation(app.world_mut(), |navigation| navigation.back()).unwrap());
        settle_navigation(&mut app);
        assert_eq!(
            app.world()
                .resource::<PageNavigationState>()
                .current()
                .unwrap()
                .route_id,
            R_LIBRARY
        );
    }
}
