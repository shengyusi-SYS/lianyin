use bevy::ecs::{observer::On, system::Commands, world::CommandQueue};
use bevy::prelude::*;
use lianyin_share::structs::{
    invoke::{
        CompleteSourceDescriptor, InvokeSenderTrait, LibraryPlayScope, PlayLibraryInvoke, RemotePlayContext,
        SourceSortDescriptor,
    },
    music::MusicId,
    music_list::{SortField, SortOrder},
};
use ui_widget::TapActivate;

use crate::router_setup::{R_LIBRARY_DETAIL, ResLibraryDetailContext};
use crate::ui::observer::playback_failure::playback_action_was_cancelled;
use crate::ui::playback_projection::selection_feedback::{selection_result, selection_task};
use crate::ui::ui_component::UiPlayLibraryBtn;
use crate::ui::ui_event::{
    PlayLibrary, RemoteLibraryAllSubtreeAttemptFinished, RemoteLibraryAllSubtreeAttemptOutcome,
    RemoteLibraryAllSubtreeAttemptStarted,
};
use crate::ui::view::library_detail::{
    LibraryDetailCurrentSort, LibraryDetailPageInstanceId, pending_play::RemoteLibraryAllSubtreePending,
};
use crate::ui::widget::pooled_music_list::MusicListDataSource;

pub fn on_click_play_library(ev: On<TapActivate>, mut commands: Commands, button_query: Query<&UiPlayLibraryBtn>) {
    let Ok(btn) = button_query.get(ev.event_target()) else {
        return;
    };
    debug!(
        "Clicked play library button: {}, all: {}, endpoint: {:?}",
        btn.id, btn.all, btn.endpoint_id
    );
    commands.trigger(PlayLibrary {
        id: btn.id.clone(),
        name: btn.name.clone(),
        all: btn.all,
        endpoint_id: btn.endpoint_id.clone(),
    });
}

fn ordered_music_ids_from_data_source(data_source: Option<&MusicListDataSource>) -> Vec<MusicId> {
    data_source
        .map(|items| items.items.iter().map(|item| item.music.id.clone()).collect())
        .unwrap_or_default()
}

fn current_library_hint_ids(
    data_source: Option<&MusicListDataSource>,
    library_id: &str,
    endpoint_id: Option<&str>,
) -> Vec<MusicId> {
    let Some(data_source) = data_source else {
        return Vec::new();
    };

    match endpoint_id {
        Some(endpoint_id) => data_source
            .remote_context
            .as_ref()
            .filter(|remote| remote.endpoint_id == endpoint_id && remote.library_id == library_id)
            .filter(|_| data_source.fully_loaded)
            .map(|_| ordered_music_ids_from_data_source(Some(data_source)))
            .unwrap_or_default(),
        None => ordered_music_ids_from_data_source(Some(data_source)),
    }
}

pub fn on_play_library(
    event: On<PlayLibrary>,
    mut commands: Commands,
    router: Res<crate::router_setup::PageNavigationState>,
    lib_ctx: Res<ResLibraryDetailContext>,
    sources: Query<&MusicListDataSource>,
    library_sort_query: Query<&LibraryDetailCurrentSort>,
    page_instance_query: Query<&LibraryDetailPageInstanceId>,
    mut pending: ResMut<RemoteLibraryAllSubtreePending>,
    cache: Option<Res<crate::ui::player_state_cache::PlayerStateCache>>,
) {
    let Some(guard) =
        crate::ui::playback_projection::selection_feedback::selection_guard(&mut commands, cache.as_deref(), None)
    else {
        return;
    };
    let library_id = event.id.clone();
    let library_name = event.name.clone();
    let include_children = event.all;
    let endpoint_id = event.endpoint_id.clone();
    let page = router
        .current()
        .filter(|frame| {
            frame.route_id.as_str() == R_LIBRARY_DETAIL
                && lib_ctx.meta.as_ref().is_some_and(|meta| meta.id == library_id)
                && lib_ctx.endpoint_id == endpoint_id
        })
        .and_then(|frame| frame.instance());
    let music_ids = current_library_hint_ids(
        page.and_then(|owner| sources.get(owner).ok()),
        &library_id,
        endpoint_id.as_deref(),
    );
    debug!(
        "Playing library: {}, include_children: {}, endpoint: {:?}",
        library_id, include_children, endpoint_id
    );
    let source_sort = page
        .and_then(|owner| library_sort_query.get(owner).ok())
        .map(|sort| SourceSortDescriptor {
            field: sort.sort_field,
            order: sort.sort_order,
        })
        .unwrap_or(SourceSortDescriptor {
            field: SortField::Title,
            order: SortOrder::Asc,
        });
    let allsubtree_attempt = if include_children {
        match endpoint_id.clone() {
            Some(endpoint_id) => {
                let Some(frame) = router.current() else {
                    return;
                };
                let Some(instance) = frame.instance() else {
                    return;
                };
                let Ok(page_instance_id) = page_instance_query.get(instance) else {
                    return;
                };
                let Some(attempt) = pending.allocate_attempt(
                    page_instance_id.0.clone(),
                    endpoint_id,
                    library_id.clone(),
                    source_sort.clone(),
                ) else {
                    info!("remote allsubtree pending attempt already active; dropping repeated click");
                    return;
                };
                Some(attempt)
            }
            None => None,
        }
    } else {
        None
    };
    let source_descriptor = match endpoint_id.clone() {
        Some(endpoint_id) => Some(CompleteSourceDescriptor::RemoteLibrary {
            endpoint_id,
            library_id: library_id.clone(),
            library_name: library_name.clone(),
            include_children,
            play_scope: if include_children {
                LibraryPlayScope::AllSubtree
            } else {
                LibraryPlayScope::Directory
            },
            sort: source_sort,
            visible_tracks: page
                .and_then(|owner| sources.get(owner).ok())
                .filter(|_| !music_ids.is_empty())
                .map(|list| list.items.iter().map(|i| (&i.music).into()).collect())
                .unwrap_or_default(),
        }),
        None => Some(CompleteSourceDescriptor::Library {
            library_id: library_id.clone(),
            include_children,
            play_scope: if include_children {
                LibraryPlayScope::AllSubtree
            } else {
                LibraryPlayScope::Directory
            },
            sort: source_sort,
            visible_music_ids_hint: music_ids.clone(),
        }),
    };
    let remote_context = endpoint_id.map(|eid| RemotePlayContext {
        endpoint_id: eid,
        library_id: library_id.clone(),
    });
    if let Some(attempt) = allsubtree_attempt.clone() {
        commands.trigger(RemoteLibraryAllSubtreeAttemptStarted { attempt });
    }
    let task = selection_task(&mut commands, guard.clone(), None, async move |ivk| {
        let library_id = library_id.clone();
        let mut command_queue = CommandQueue::default();

        let result = ivk
            .play_library(PlayLibraryInvoke {
                guard,
                library_id,
                include_children,
                music_ids,
                source_descriptor,
                remote_context,
            })
            .await;

        let receipt = result.as_ref().ok().cloned();
        if let Some(attempt) = allsubtree_attempt {
            match result {
                Ok(_) => {
                    command_queue.push(move |world: &mut World| {
                        world.commands().trigger(RemoteLibraryAllSubtreeAttemptFinished {
                            page_instance_id: attempt.page_instance_id,
                            pending_attempt_seq: attempt.pending_attempt_seq,
                            outcome: RemoteLibraryAllSubtreeAttemptOutcome::Success,
                        });
                    });
                }
                Err(err) if playback_action_was_cancelled(&err) => {
                    // The owner invalidated this unfinished attempt. Reuse the
                    // existing quiet completion to release its pending popup.
                    command_queue.push(move |world: &mut World| {
                        world.commands().trigger(RemoteLibraryAllSubtreeAttemptFinished {
                            page_instance_id: attempt.page_instance_id,
                            pending_attempt_seq: attempt.pending_attempt_seq,
                            outcome: RemoteLibraryAllSubtreeAttemptOutcome::ContextInvalidated,
                        });
                    });
                }
                Err(err) => {
                    tracing::error!(error = %err, "Remote full-library playback invoke failed");
                    command_queue.push(move |world: &mut World| {
                        world.commands().trigger(RemoteLibraryAllSubtreeAttemptFinished {
                            page_instance_id: attempt.page_instance_id,
                            pending_attempt_seq: attempt.pending_attempt_seq,
                            outcome: RemoteLibraryAllSubtreeAttemptOutcome::Failure,
                        });
                    });
                }
            }
        } else {
            return Ok(selection_result(result, "play_library", None));
        }

        Ok((receipt, command_queue))
    });
    commands.trigger(task);
}

#[cfg(test)]
mod tests {
    use crate::plugin::AsyncTask;
    use crate::router_setup::PageArgs;
    use crate::router_setup::TestNavigationPlugin;
    use lianyin_share::structs::invoke::{Ivk, PlaybackReceipt};
    use tokio::sync::mpsc;

    use super::*;

    fn playback_cache() -> crate::ui::player_state_cache::PlayerStateCache {
        use lianyin_share::structs::player_state::{ZoneControlAuthoritySnapshot, ZoneControlAuthorityState};
        let mut cache = crate::ui::player_state_cache::PlayerStateCache::default();
        let target = crate::zone_test_support::target("zone-a");
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(target.host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active { target },
            summaries: vec![],
        });
        cache
    }

    #[derive(Resource, Default)]
    struct CapturedPlayLibraryTasks(Vec<AsyncTask>);

    fn capture_play_library_task(mut event: On<AsyncTask>, mut tasks: ResMut<CapturedPlayLibraryTasks>) {
        tasks.0.push(AsyncTask(event.0.take()));
    }

    #[derive(Resource, Default)]
    struct CapturedPlaybackWarnings(Vec<String>);

    // T2: the production observer's AsyncTask must take the remote-allsubtree
    // result branch, then the real completion consumer must settle the popup.
    // The typed Invoke reply is the only substituted boundary; no backend or renderer runs.
    async fn assert_remote_allsubtree_completion(result: anyhow::Result<PlaybackReceipt>, expected_warnings: &[&str]) {
        use crate::ui::{
            popup::PopupLayer,
            ui_event::WarningEvent,
            view::library_detail::pending_play::{
                RemoteLibraryAllSubtreePopupOverlay, on_remote_library_allsubtree_attempt_finished,
                on_remote_library_allsubtree_attempt_started,
            },
        };
        use bevy::input_focus::{FocusCause, InputFocus};
        use ui_widget::design_system::{ForeignOverlay, OpenOverlays, RequestClose};
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .add_plugins(bevy::window::WindowPlugin {
                primary_window: None,
                ..default()
            })
            .add_plugins(AssetPlugin::default())
            .add_plugins(bevy::input::InputPlugin)
            .add_plugins(bevy::input_focus::InputFocusPlugin)
            .add_plugins(bevy::ui_widgets::ModalDialogPlugin)
            .add_plugins(ui_widget::design_system::DesignSystemPlugin)
            .add_plugins(crate::router_setup::TestNavigationPlugin)
            .init_asset::<bevy_resvg::vector::asset::SvgAsset>()
            .init_resource::<ResLibraryDetailContext>()
            .init_resource::<RemoteLibraryAllSubtreePending>()
            .init_resource::<CapturedPlayLibraryTasks>()
            .insert_resource(playback_cache())
            .init_resource::<CapturedPlaybackWarnings>()
            .insert_resource(crate::i18n::build_i18n("en"))
            .add_observer(capture_play_library_task)
            .add_observer(on_play_library)
            .add_observer(on_remote_library_allsubtree_attempt_started)
            .add_observer(on_remote_library_allsubtree_attempt_finished)
            .add_observer(
                |event: On<WarningEvent>, mut captured: ResMut<CapturedPlaybackWarnings>| {
                    captured.0.push(event.i18n_key.clone());
                },
            );
        crate::plugin::async_task::install_deferred_tasks(&mut app);
        let icons = crate::plugin::svg_icon::Icons::new(app.world().resource::<AssetServer>().clone());
        app.insert_resource(crate::plugin::svg_icon::ResSvgIcons { icons });
        crate::router_setup::register_page_fixture(
            &mut app,
            R_LIBRARY_DETAIL,
            |world: &mut World, _: Entity, _: &PageArgs| {
                world
                    .spawn(LibraryDetailPageInstanceId("allsubtree-result-page".into()))
                    .id()
            },
        );
        crate::router_setup::push_page_fixture(app.world_mut(), R_LIBRARY_DETAIL, PageArgs::new());
        crate::router_setup::test_support::settle_navigation(&mut app);
        let layer = app
            .world_mut()
            .query_filtered::<Entity, With<PopupLayer>>()
            .single(app.world())
            .expect("navigation owns the single popup layer");
        let sibling = app.world_mut().spawn((Node::default(), ChildOf(layer))).id();
        app.world_mut().trigger(PlayLibrary {
            id: "remote-library".into(),
            name: "Remote library".into(),
            all: true,
            endpoint_id: Some("remote-source".into()),
        });
        app.world_mut().flush();
        assert!(
            app.world()
                .resource::<RemoteLibraryAllSubtreePending>()
                .active
                .is_some()
        );
        let popup = app
            .world_mut()
            .query_filtered::<Entity, With<RemoteLibraryAllSubtreePopupOverlay>>()
            .single(app.world())
            .expect("the production start observer opens the pending popup");
        assert!(
            app.world().get_entity(sibling).is_ok(),
            "opening preserves sibling content"
        );
        assert_eq!(app.world().resource::<OpenOverlays>().top(), Some(popup));
        app.world_mut().trigger(RequestClose { source: popup });
        app.world_mut().flush();
        assert_eq!(
            app.world().resource::<OpenOverlays>().top(),
            Some(popup),
            "busy close is refused"
        );
        // Neither a previous sequence nor a previous page may retire this request.
        let attempt = app
            .world()
            .resource::<RemoteLibraryAllSubtreePending>()
            .active
            .clone()
            .unwrap();
        for (page_instance_id, pending_attempt_seq) in [
            (attempt.page_instance_id.clone(), attempt.pending_attempt_seq + 1),
            ("retired-page".into(), attempt.pending_attempt_seq),
        ] {
            app.world_mut().trigger(RemoteLibraryAllSubtreeAttemptFinished {
                page_instance_id,
                pending_attempt_seq,
                outcome: RemoteLibraryAllSubtreeAttemptOutcome::Failure,
            });
        }
        app.world_mut().flush();
        assert_eq!(app.world().resource::<OpenOverlays>().top(), Some(popup));
        assert!(app.world().resource::<CapturedPlaybackWarnings>().0.is_empty());
        app.world_mut().entity_mut(sibling).insert(ForeignOverlay {
            return_focus: None,
            backdrop: None,
        });
        app.world_mut()
            .resource_mut::<InputFocus>()
            .set(sibling, FocusCause::Navigated);
        app.world_mut().flush();
        assert_eq!(app.world().resource::<OpenOverlays>().top(), Some(sibling));
        let mut tasks = std::mem::take(&mut app.world_mut().resource_mut::<CapturedPlayLibraryTasks>().0);
        let mut task = tasks.pop().expect("production observer emits a play-library task");
        assert!(tasks.is_empty());
        let run = task.0.take().expect("play-library task has a body");
        let (ivk_tx, mut ivk_rx) = mpsc::channel(1);
        let invocation = tokio::spawn(run(crate::invoke_sender::InvokeSender { ivk_tx }));
        let Ivk::Sequenced { request, .. } = ivk_rx.recv().await.expect("play-library invoke is sent") else {
            panic!("expected ordered playback request");
        };
        let Ivk::PlayLibrary(reply, params) = *request else {
            panic!("unexpected invoke");
        };
        assert!(params.include_children);
        assert!(matches!(
            params.source_descriptor,
            Some(CompleteSourceDescriptor::RemoteLibrary { .. })
        ));
        reply.send(result).expect("reply with the original typed result");
        let mut commands = invocation
            .await
            .expect("play-library task does not panic")
            .expect("play-library task produces its completion commands");
        commands.apply(app.world_mut());
        app.world_mut().flush();
        assert!(
            app.world()
                .resource::<RemoteLibraryAllSubtreePending>()
                .active
                .is_none()
        );
        assert_eq!(app.world().get::<Visibility>(popup), Some(&Visibility::Hidden));
        assert_eq!(app.world().resource::<OpenOverlays>().top(), Some(sibling));
        assert_eq!(app.world().resource::<InputFocus>().get(), Some(sibling));
        app.update();
        app.update();
        assert!(
            app.world().get_entity(popup).is_err(),
            "completion closes the pending popup"
        );
        assert!(
            app.world().get_entity(sibling).is_ok(),
            "completion preserves sibling content"
        );
        assert_eq!(app.world().resource::<CapturedPlaybackWarnings>().0, expected_warnings);
    }

    #[tokio::test]
    async fn remote_allsubtree_cancelled_invoke_closes_pending_without_warning() {
        assert_remote_allsubtree_completion(
            Err(
                anyhow::Error::new(lianyin_share::structs::invoke::PlaybackActionCancelled)
                    .context("library request was superseded"),
            ),
            &[],
        )
        .await;
    }

    #[tokio::test]
    async fn remote_allsubtree_source_failure_still_closes_pending_with_warning() {
        assert_remote_allsubtree_completion(
            Err(
                anyhow::Error::new(lianyin_share::structs::invoke::PlaybackActionFailure::RemoteSourceAccessDenied)
                    .context("library source unavailable"),
            ),
            &["library-detail-allsubtree-failed"],
        )
        .await;
    }

    #[tokio::test]
    async fn remote_allsubtree_success_retires_owned_popup_beneath_another_overlay() {
        assert_remote_allsubtree_completion(
            Ok(PlaybackReceipt::Prepared {
                zone_id: "zone-a".into(),
            }),
            &[],
        )
        .await;
    }

    #[tokio::test]
    async fn library_detail_file_modified_play_descriptor_all_play_preserves_current_sort() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .add_plugins(TestNavigationPlugin::default())
            .init_resource::<ResLibraryDetailContext>()
            .init_resource::<RemoteLibraryAllSubtreePending>()
            .init_resource::<CapturedPlayLibraryTasks>()
            .insert_resource(playback_cache())
            .add_observer(capture_play_library_task)
            .add_observer(on_play_library);
        app.world_mut().spawn(LibraryDetailCurrentSort {
            sort_field: SortField::Artist,
            sort_order: SortOrder::Asc,
        });
        app.world_mut().resource_mut::<ResLibraryDetailContext>().meta =
            Some(lianyin_share::structs::library::LibraryMeta {
                id: "local-library".into(),
                ..default()
            });
        crate::router_setup::register_page_fixture(&mut app, R_LIBRARY_DETAIL, |world, _, _| {
            world
                .spawn(LibraryDetailCurrentSort {
                    sort_field: SortField::FileModified,
                    sort_order: SortOrder::Desc,
                })
                .id()
        });
        crate::router_setup::push_page_fixture(app.world_mut(), R_LIBRARY_DETAIL, PageArgs::new());
        crate::router_setup::test_support::settle_navigation(&mut app);

        app.world_mut().trigger(PlayLibrary {
            id: "local-library".to_string(),
            name: "Local library".to_string(),
            all: true,
            endpoint_id: None,
        });
        app.world_mut().flush();

        let mut tasks = std::mem::take(&mut app.world_mut().resource_mut::<CapturedPlayLibraryTasks>().0);
        let mut task = tasks.pop().expect("production observer emits one play-library task");
        assert!(tasks.is_empty());
        let run = task.0.take().expect("play-library task has a body");
        let (ivk_tx, mut ivk_rx) = mpsc::channel(1);
        let invocation = tokio::spawn(run(crate::invoke_sender::InvokeSender { ivk_tx }));
        let Ivk::Sequenced { request, .. } = ivk_rx.recv().await.expect("play-library invoke is sent") else {
            panic!("expected ordered playback request");
        };
        let Ivk::PlayLibrary(reply, params) = *request else {
            panic!("unexpected invoke");
        };
        let Some(CompleteSourceDescriptor::Library { sort, .. }) = params.source_descriptor else {
            panic!("local library play must carry a complete source descriptor");
        };
        assert_eq!(sort.field, SortField::FileModified);
        assert_eq!(sort.order, SortOrder::Desc);
        reply
            .send(Ok(lianyin_share::structs::invoke::PlaybackReceipt::Prepared {
                zone_id: "zone-a".into(),
            }))
            .expect("reply play-library success");
        invocation
            .await
            .expect("play-library task does not panic")
            .expect("play-library task succeeds");
    }
}
