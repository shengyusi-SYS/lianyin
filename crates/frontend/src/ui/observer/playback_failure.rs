use bevy::{ecs::world::CommandQueue, prelude::*};
use lianyin_share::structs::{permission::Permissions, player_state::PlaybackState};

use crate::ui::{
    playback_display_clock::PlaybackDisplayClock,
    playback_projection::SourceProblem,
    playback_projection::current_zone::CurrentZonePlaybackProjection,
    playback_projection::output_names::{ZoneOutputNames, output_display_name},
    ui_event::WarningEvent,
    widget::control_bar::handlers::control_bar_capabilities,
};

pub(crate) const PLAYBACK_ACTION_FAILED_KEY: &str = "playback-action-failed";
pub(crate) const PLAYBACK_NO_ACTIVE_ZONE_KEY: &str = "playback-no-active-zone";
const PLAYBACK_RUNTIME_FAILED_KEY: &str = "playback-runtime-failed";

#[derive(Resource, Default)]
pub(super) struct PlaybackFailureFeedbackState {
    zone_id: Option<String>,
    playback_state: Option<PlaybackState>,
    source_notices: std::collections::HashMap<
        lianyin_share::structs::zone_control::ZoneTarget,
        std::collections::HashSet<uuid::Uuid>,
    >,
}

impl PlaybackFailureFeedbackState {
    fn observe(&mut self, zone_id: Option<&str>, playback_state: Option<PlaybackState>) -> bool {
        if self.zone_id.as_deref() != zone_id {
            self.zone_id = zone_id.map(str::to_string);
            self.playback_state = None;
        }

        let Some(playback_state) = playback_state else {
            return false;
        };
        let entered_error = playback_state == PlaybackState::Error && self.playback_state != Some(PlaybackState::Error);
        self.playback_state = Some(playback_state);
        entered_error
    }
}

pub(crate) fn trigger_missing_playback_zone_warning(commands: &mut Commands) {
    commands.trigger(WarningEvent {
        i18n_key: PLAYBACK_NO_ACTIVE_ZONE_KEY.to_string(),
        args: Default::default(),
    });
}

pub(crate) fn playback_invoke_command<T>(
    result: anyhow::Result<T>,
    action: &'static str,
    zone_id: Option<String>,
) -> CommandQueue {
    let mut command_queue = CommandQueue::default();
    if let Err(error) = result {
        if playback_action_was_cancelled(&error)
            || error.chain().any(|cause| {
                cause
                    .downcast_ref::<lianyin_share::structs::invoke::PlaybackSourceFailureReported>()
                    .is_some()
            })
        {
            return command_queue;
        }
        tracing::error!(
            action,
            zone_id = zone_id.as_deref().unwrap_or(""),
            error = %error,
            "Playback invoke failed"
        );
        let warning_key = playback_failure_warning_key(&error);
        command_queue.push(move |world: &mut World| {
            world.commands().trigger(WarningEvent {
                i18n_key: warning_key.to_string(),
                args: Default::default(),
            });
        });
    }
    command_queue
}

pub(crate) fn seek_invoke_command<T: Send + 'static>(
    result: anyhow::Result<T>,
    action: &'static str,
    zone_id: String,
    local_seq: u64,
) -> CommandQueue {
    let rejected = result
        .as_ref()
        .err()
        .is_some_and(|error| !playback_action_unconfirmed(error));
    let mut queue = CommandQueue::default();
    queue.push(move |world: &mut World| {
        let now = world.resource::<Time<Real>>().elapsed_secs_f64();
        if world
            .resource_mut::<PlaybackDisplayClock>()
            .finish_local_seek_request(local_seq, rejected, now)
        {
            playback_invoke_command(result, action, Some(zone_id)).apply(world);
        }
    });
    queue
}

fn playback_action_unconfirmed(error: &anyhow::Error) -> bool {
    use lianyin_share::structs::zone_control::{ZoneCommandAttemptError, ZoneInputFailure};

    error.chain().any(|cause| {
        matches!(
            cause.downcast_ref::<ZoneCommandAttemptError>(),
            Some(ZoneCommandAttemptError {
                failure: ZoneInputFailure::Unconfirmed(_),
                ..
            })
        )
    })
}

pub(super) fn playback_action_was_cancelled(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<lianyin_share::structs::invoke::PlaybackActionCancelled>()
            .is_some()
    })
}

fn playback_failure_warning_key(error: &anyhow::Error) -> &'static str {
    use lianyin_share::structs::{
        invoke::PlaybackActionFailure,
        request::PlaybackSourceFailure,
        zone_control::{ZoneAccessError, ZoneCommandAttemptError, ZoneCommandError, ZoneInputFailure},
    };

    if error.chain().any(|cause| {
        matches!(
            cause.downcast_ref::<ZoneAccessError>(),
            Some(ZoneAccessError::CapabilityDenied)
        ) || matches!(
            cause.downcast_ref::<ZoneCommandError>(),
            Some(ZoneCommandError::Access(ZoneAccessError::CapabilityDenied))
        ) || matches!(
            cause.downcast_ref::<ZoneCommandAttemptError>(),
            Some(ZoneCommandAttemptError {
                failure: ZoneInputFailure::Rejected(ZoneCommandError::Access(ZoneAccessError::CapabilityDenied)),
                ..
            })
        )
    }) {
        return "playback-zone-permission-denied";
    }
    if playback_action_unconfirmed(error) {
        return "playback-action-unconfirmed";
    }
    if let Some(failure) = error.downcast_ref::<PlaybackSourceFailure>() {
        return SourceProblem::from(*failure).message;
    }
    let failure = error.downcast_ref::<PlaybackActionFailure>().copied().or_else(|| {
        error
            .chain()
            .find_map(|cause| cause.downcast_ref::<PlaybackActionFailure>().copied())
    });
    match failure {
        Some(PlaybackActionFailure::NoReadableAudioFiles) => "opened-files-unavailable",
        Some(PlaybackActionFailure::LocalHlsManifest) => "opened-playlist-hls",
        Some(PlaybackActionFailure::RemoteSourceConnection) => "playback-source-connection-failed",
        Some(PlaybackActionFailure::RemoteSourceAccessDenied) => "playback-source-access-denied",
        Some(PlaybackActionFailure::RemoteSourceUnavailable) => "playback-source-unavailable",
        Some(PlaybackActionFailure::RemoteSourceServiceUnavailable) => "playback-source-service-unavailable",
        None => PLAYBACK_ACTION_FAILED_KEY,
    }
}

pub(super) fn warn_on_current_zone_playback_error(
    projection: Option<Res<CurrentZonePlaybackProjection>>,
    mut feedback: ResMut<PlaybackFailureFeedbackState>,
    directories: Query<&ZoneOutputNames>,
    i18n: Res<crate::i18n::I18n>,
    cache: Option<Res<crate::ui::player_state_cache::PlayerStateCache>>,
    mut commands: Commands,
) {
    let zone_id = projection.as_deref().and_then(CurrentZonePlaybackProjection::zone_id);
    let snapshot = projection.as_deref().and_then(CurrentZonePlaybackProjection::snapshot);
    let playback_state = snapshot.and_then(|state| state.playback_state);
    let entered_error = feedback.observe(zone_id, playback_state);
    let notices = snapshot.map_or(&[][..], crate::ui::playback_projection::source_notices);
    // Keep only notices still owned by a cached Zone, including an inactive Zone.
    // Switching the current projection does not create a new source failure.
    if let Some(cache) = cache.as_deref() {
        feedback.source_notices.retain(|target, observed| {
            let cached = cache
                .state_for_target(target)
                .and_then(|state| state.source_failure.as_ref());
            observed.retain(|id| {
                cached.is_some_and(|failure| failure.notices.iter().any(|notice| notice.notice_id == *id))
            });
            !observed.is_empty()
        });
    }
    let Some(target) = projection.as_deref().and_then(CurrentZonePlaybackProjection::target) else {
        return;
    };
    if notices.is_empty() {
        // The normal playback path needs neither a cloned target nor a notice set.
        if cache.is_none() {
            feedback.source_notices.remove(target);
        }
        if !entered_error {
            return;
        }
        let key = cache
            .as_deref()
            .and_then(|cache| crate::ui::playback_projection::outputs::output_failure_key(cache, target))
            .unwrap_or(PLAYBACK_RUNTIME_FAILED_KEY);
        commands.trigger(WarningEvent {
            i18n_key: key.to_string(),
            args: Default::default(),
        });
        return;
    }
    let observed = feedback.source_notices.entry(target.clone()).or_default();
    observed.retain(|id| notices.iter().any(|notice| notice.notice_id == *id));
    for notice in notices {
        if !observed.insert(notice.notice_id) {
            continue;
        }
        use lianyin_share::structs::player_state::SourceFailureNoticeScope;
        let problem = SourceProblem::from(notice.failure);
        let mut args = std::collections::HashMap::from([("reason".into(), i18n.t(problem.message))]);
        let key = match &notice.scope {
            SourceFailureNoticeScope::CommonSource => {
                let can_retry = snapshot.is_some_and(crate::ui::playback_projection::can_retry_source)
                    && cache.as_deref().is_some_and(|cache| {
                        control_bar_capabilities(cache, &target.zone_id)
                            .is_ok_and(|caps| caps.allows(Permissions::ZONE_TRANSPORT))
                    });
                if can_retry {
                    "playback-source-common-retry"
                } else {
                    "playback-source-common-failed"
                }
            }
            SourceFailureNoticeScope::Target { device_id } => {
                let cached = cache
                    .as_deref()
                    .and_then(|cache| cache.saved_output_name(target, device_id));
                let name = output_display_name(target, device_id, directories.iter(), cached, &i18n)
                    .unwrap_or_else(|| i18n.t("zone-clients-output"));
                args.insert("target".into(), name);
                if problem.retryable
                    && let Some(status) = cache.as_deref().and_then(|cache| {
                        crate::ui::playback_projection::outputs::recovery_key(cache, target, device_id)
                    })
                {
                    args.insert("reason".into(), i18n.t(status));
                }
                "playback-source-target-failed"
            }
        };
        commands.trigger(WarningEvent {
            i18n_key: key.into(),
            args,
        });
    }
}

#[cfg(test)]
mod tests {
    use bevy::prelude::*;
    use lianyin_share::structs::player_state::{
        PlaybackState, PlayerState, ZoneControlAuthoritySnapshot, ZoneControlAuthorityState,
    };

    use crate::{
        i18n::build_i18n,
        ui::{
            observer::ObserverPlugin,
            playback_projection::current_zone::{
                CurrentZonePlaybackProjection, refresh_current_zone_projection_resource,
            },
            player_state_cache::PlayerStateCache,
            ui_event::WarningEvent,
        },
    };

    use super::{PlaybackFailureFeedbackState, playback_failure_warning_key, playback_invoke_command};

    #[derive(Resource, Default)]
    struct CapturedWarnings(Vec<String>);

    // T1: exercise the actual deferred WarningEvent consumer in an isolated World.
    #[test]
    fn playback_cancelled_invoke_is_quiet_but_unrelated_failure_still_warns() {
        let mut world = World::new();
        world.init_resource::<CapturedWarnings>();
        world.add_observer(|event: On<WarningEvent>, mut warnings: ResMut<CapturedWarnings>| {
            warnings.0.push(event.i18n_key.clone());
        });
        let cancelled = anyhow::Error::new(lianyin_share::structs::invoke::PlaybackActionCancelled)
            .context("load queue interrupted");
        playback_invoke_command(Err::<(), _>(cancelled), "play_music", Some("zone-a".into())).apply(&mut world);
        world.flush();
        assert!(
            world.resource::<CapturedWarnings>().0.is_empty(),
            "a superseded request must not produce playback-action-failed"
        );

        playback_invoke_command(
            Err::<(), _>(anyhow::anyhow!("precise operation grant is stale")),
            "play_music",
            Some("zone-a".into()),
        )
        .apply(&mut world);
        world.flush();
        assert_eq!(world.resource::<CapturedWarnings>().0, vec!["playback-action-failed"]);
    }

    #[test]
    fn playback_source_http_failures_each_emit_one_specific_warning() {
        use lianyin_share::structs::invoke::PlaybackActionFailure;
        for (cause, key) in [
            (
                PlaybackActionFailure::RemoteSourceAccessDenied,
                "playback-source-access-denied",
            ),
            (
                PlaybackActionFailure::RemoteSourceUnavailable,
                "playback-source-unavailable",
            ),
            (
                PlaybackActionFailure::RemoteSourceServiceUnavailable,
                "playback-source-service-unavailable",
            ),
        ] {
            let mut app = App::new();
            app.init_resource::<CapturedWarnings>().add_observer(
                |event: On<WarningEvent>, mut warnings: ResMut<CapturedWarnings>| {
                    warnings.0.push(event.i18n_key.clone());
                },
            );
            let mut queue = playback_invoke_command(
                Err::<(), _>(anyhow::Error::new(cause).context("load failed")),
                "play_music",
                Some("zone-a".into()),
            );
            queue.apply(app.world_mut());
            app.world_mut().flush();
            assert_eq!(app.world().resource::<CapturedWarnings>().0, vec![key]);
        }
    }

    #[test]
    fn playback_source_http_warnings_are_localized() {
        let zh = build_i18n("zh-CN");
        let en = build_i18n("en");
        for (key, chinese, english) in [
            (
                "playback-source-access-denied",
                "当前无法访问此音源，请检查共享权限。",
                "Cannot access this audio source. Check its sharing permissions.",
            ),
            (
                "playback-source-unavailable",
                "此音源已不可用。",
                "This audio source is no longer available.",
            ),
            (
                "playback-source-service-unavailable",
                "音源服务暂时不可用。",
                "The audio source service is temporarily unavailable.",
            ),
            (
                "playback-source-timeout",
                "读取音源超时。",
                "Reading the audio source timed out.",
            ),
        ] {
            assert_eq!(zh.t(key), chinese);
            assert_eq!(en.t(key), english);
        }
    }

    #[test]
    fn playback_unconfirmed_command_uses_distinct_feedback() {
        use lianyin_share::structs::zone_control::{ZoneCommandAttemptError, ZoneInputFailure};
        let error = anyhow::Error::new(ZoneCommandAttemptError {
            target: crate::zone_test_support::target("zone-a"),
            operation_id: None,
            failure: ZoneInputFailure::Unconfirmed("reply unavailable".into()),
        })
        .context("playback invoke");
        assert_eq!(playback_failure_warning_key(&error), "playback-action-unconfirmed");
    }

    #[test]
    fn playback_source_connection_warning_is_localized() {
        assert_eq!(
            build_i18n("zh-CN").t("playback-source-connection-failed"),
            "无法连接音源设备，请检查网络及设备是否在线。"
        );
        assert_eq!(
            build_i18n("en").t("playback-source-connection-failed"),
            "Cannot connect to the audio source device. Check your network and whether the device is online."
        );
    }

    #[test]
    fn playback_source_connection_failure_replaces_generic_warning() {
        let mut app = App::new();
        app.init_resource::<CapturedWarnings>().add_observer(
            |event: On<WarningEvent>, mut warnings: ResMut<CapturedWarnings>| {
                warnings.0.push(event.i18n_key.clone());
            },
        );
        let error = anyhow::Error::new(lianyin_share::structs::invoke::PlaybackActionFailure::RemoteSourceConnection)
            .context("source preparation failed");
        let mut failure = playback_invoke_command(Err::<(), _>(error), "play_music", Some("zone-a".into()));
        failure.apply(app.world_mut());
        app.world_mut().flush();
        assert_eq!(
            app.world().resource::<CapturedWarnings>().0,
            vec!["playback-source-connection-failed"]
        );

        use lianyin_share::structs::request::{
            PlaybackSourceCause, PlaybackSourceFailure, PlaybackSourceScope, PlaybackSourceStage,
        };
        let error = anyhow::Error::new(lianyin_share::structs::invoke::PlaybackActionFailure::RemoteSourceConnection)
            .context(PlaybackSourceFailure {
                stage: PlaybackSourceStage::Preparation,
                scope: PlaybackSourceScope::RemoteContentHead,
                cause: PlaybackSourceCause::TransportTimeout,
            });
        playback_invoke_command(Err::<(), _>(error), "play_music", Some("zone-a".into())).apply(app.world_mut());
        app.world_mut().flush();
        assert_eq!(
            app.world().resource::<CapturedWarnings>().0,
            vec!["playback-source-connection-failed", "playback-source-timeout"]
        );
    }

    #[test]
    fn playback_invoke_failure_warns_and_success_stays_quiet() {
        let mut app = App::new();
        app.init_resource::<CapturedWarnings>().add_observer(
            |event: On<WarningEvent>, mut warnings: ResMut<CapturedWarnings>| {
                warnings.0.push(event.i18n_key.clone());
            },
        );

        let mut success = playback_invoke_command(Ok(()), "play_music", Some("zone-a".to_string()));
        success.apply(app.world_mut());
        app.world_mut().flush();
        assert!(app.world().resource::<CapturedWarnings>().0.is_empty());

        let mut failure = playback_invoke_command(
            Err::<(), _>(anyhow::anyhow!("backend detail must not reach UI")),
            "play_music",
            Some("zone-a".to_string()),
        );
        failure.apply(app.world_mut());
        app.world_mut().flush();
        assert_eq!(
            app.world().resource::<CapturedWarnings>().0,
            vec!["playback-action-failed"]
        );
    }

    #[test]
    fn playback_runtime_error_warns_only_on_entry_edge() {
        let mut state = PlaybackFailureFeedbackState::default();

        assert!(!state.observe(Some("zone-a"), Some(PlaybackState::Playing)));
        assert!(state.observe(Some("zone-a"), Some(PlaybackState::Error)));
        assert!(!state.observe(Some("zone-a"), Some(PlaybackState::Error)));
        assert!(!state.observe(Some("zone-a"), None));
        assert!(!state.observe(Some("zone-a"), Some(PlaybackState::Paused)));
        assert!(state.observe(Some("zone-a"), Some(PlaybackState::Error)));
        assert!(!state.observe(None, None));
    }

    #[test]
    fn playback_runtime_error_system_emits_warning_only_on_entry_edge() {
        use lianyin_share::structs::player_state::{
            PreciseSyncFailure, ZoneAuthoritySummary, ZoneSyncSnapshot, ZoneSyncState,
        };
        let mut cache = PlayerStateCache::default();
        assert!(cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-a".to_string())
            },
            summaries: vec![ZoneAuthoritySummary {
                zone_id: "zone-a".into(),
                sync_state: ZoneSyncState::Frozen,
                snapshot_version: Some(1),
                can_accept_controls: false,
                is_available: false,
            }],
        }));

        let mut app = App::new();
        app.insert_resource(build_i18n("en"))
            .insert_resource(cache)
            .init_resource::<CurrentZonePlaybackProjection>()
            .init_resource::<CapturedWarnings>()
            .add_plugins(ObserverPlugin)
            .add_observer(|event: On<WarningEvent>, mut warnings: ResMut<CapturedWarnings>| {
                warnings.0.push(event.i18n_key.clone());
            });

        let apply_state = |app: &mut App, playback_state| {
            assert!(
                app.world_mut()
                    .resource_mut::<PlayerStateCache>()
                    .apply_player_state_change(&PlayerState {
                        zone_id: "zone-a".to_string(),
                        playback_state: Some(playback_state),
                        control_authority_revision: Some(1),
                        ..Default::default()
                    })
            );
            refresh_current_zone_projection_resource(app.world_mut());
            app.update();
        };

        apply_state(&mut app, PlaybackState::Playing);
        assert!(app.world().resource::<CapturedWarnings>().0.is_empty());

        apply_state(&mut app, PlaybackState::Error);
        app.update();
        assert_eq!(
            app.world().resource::<CapturedWarnings>().0,
            vec!["playback-runtime-failed"]
        );

        apply_state(&mut app, PlaybackState::Paused);
        assert!(
            app.world_mut()
                .resource_mut::<PlayerStateCache>()
                .apply_zone_sync_snapshot(&ZoneSyncSnapshot {
                    zone_id: "zone-a".into(),
                    snapshot_version: 1,
                    sync_state: ZoneSyncState::Frozen,
                    sync_failure: Some(PreciseSyncFailure::TeardownUnproven),
                    ..Default::default()
                })
        );
        apply_state(&mut app, PlaybackState::Error);
        assert_eq!(
            app.world().resource::<CapturedWarnings>().0,
            vec!["playback-runtime-failed", "zone-output-teardown-unproven"]
        );
    }
    // T2: real cache/authority projection and scheduled WarningEvent observers;
    // a pure mapping cannot verify notification deduplication across cache refreshes.
    #[test]
    fn source_outcome_notice_survives_patch_clears_and_deduplicates_invoke() {
        use ui_widget::controls::toast::ShowToast;

        #[derive(Resource, Default)]
        struct CapturedMessages(Vec<String>);

        use lianyin_share::structs::player_state::{
            SourceFailureNotice, SourceFailureNoticeScope, SourceFailureProjection,
        };
        use lianyin_share::structs::request::{
            PlaybackSourceCause, PlaybackSourceFailure, PlaybackSourceScope, PlaybackSourceStage,
        };
        let failure = PlaybackSourceFailure {
            stage: PlaybackSourceStage::Read,
            scope: PlaybackSourceScope::RemoteContentRange,
            cause: PlaybackSourceCause::TransportTimeout,
        };
        let notice_id = uuid::Uuid::now_v7();
        let notices = SourceFailureProjection {
            notices: vec![SourceFailureNotice {
                notice_id,
                failure,
                scope: SourceFailureNoticeScope::Target {
                    device_id: "target-a".into(),
                },
            }],
        };
        // A generic error or a single failed output does not make the
        // current track a source retry. A common failure with Play does.
        let mut state = PlayerState {
            playback_state: Some(PlaybackState::Error),
            playback_control: Some(lianyin_share::structs::player_state::PlaybackControlProjection {
                next_action: lianyin_share::structs::player_state::PlaybackControlAction::Play,
                waiting_for_playback: false,
            }),
            ..Default::default()
        };
        use crate::ui::playback_projection::can_retry_source;
        assert!(!can_retry_source(&state));
        state.source_failure = Some(notices.clone());
        assert!(!can_retry_source(&state));
        state.source_failure.as_mut().unwrap().notices[0].scope = SourceFailureNoticeScope::CommonSource;
        assert!(can_retry_source(&state));
        state.source_failure.as_mut().unwrap().notices[0].failure = PlaybackSourceFailure {
            stage: PlaybackSourceStage::Codec,
            scope: PlaybackSourceScope::Decode,
            cause: PlaybackSourceCause::Unsupported,
        };
        assert!(!can_retry_source(&state));
        state.source_failure.as_mut().unwrap().notices[0].failure = failure;
        state.playback_control.as_mut().unwrap().waiting_for_playback = true;
        assert!(!can_retry_source(&state));

        let mut cache = PlayerStateCache::default();
        assert!(cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-a")
            },
            summaries: Vec::new(),
        }));
        let mut app = App::new();
        app.insert_resource(build_i18n("en"))
            .insert_resource(cache)
            .init_resource::<CurrentZonePlaybackProjection>()
            .init_resource::<CapturedWarnings>()
            .init_resource::<CapturedMessages>()
            .add_observer(|event: On<ShowToast>, mut messages: ResMut<CapturedMessages>| {
                messages.0.push(event.message.clone());
            })
            .add_plugins(ObserverPlugin)
            .add_observer(|event: On<WarningEvent>, mut warnings: ResMut<CapturedWarnings>| {
                warnings.0.push(event.i18n_key.clone())
            });
        let apply = |app: &mut App, source_failure| {
            let revision = app
                .world()
                .resource::<PlayerStateCache>()
                .control_authority_snapshot
                .as_ref()
                .unwrap()
                .control_authority_revision;
            assert!(
                app.world_mut()
                    .resource_mut::<PlayerStateCache>()
                    .apply_player_state_change(&PlayerState {
                        zone_id: "zone-a".into(),
                        playback_state: Some(PlaybackState::Playing),
                        source_failure,
                        control_authority_revision: Some(revision),
                        ..Default::default()
                    })
            );
            refresh_current_zone_projection_resource(app.world_mut());
            app.update();
        };
        // The notification must work even if the output settings page was never opened.
        app.world_mut().resource_mut::<PlayerStateCache>().apply_zone_roster(&[
            lianyin_share::structs::player_state::ZoneInfo {
                id: "zone-a".into(),
                name: "Study".into(),
                devices: vec!["target-a".into()],
                output_device_names: [("target-a".to_owned(), "Desk speaker".to_owned())].into(),
                playback_state: PlaybackState::Playing,
                current_track: None,
                volume: 1.0,
                sort_order: 0,
            },
        ]);
        apply(&mut app, Some(notices.clone()));
        assert_eq!(
            app.world().resource::<CapturedWarnings>().0,
            vec!["playback-source-target-failed"]
        );
        let messages = &app.world().resource::<CapturedMessages>().0;
        assert_eq!(messages.len(), 1);
        let message = &messages[0];
        assert!(message.contains("Desk speaker"));
        assert!(message.contains("Reading the audio source timed out."));
        assert!(!message.contains("Press Play"));

        apply(&mut app, None);
        assert_eq!(
            app.world()
                .resource::<CurrentZonePlaybackProjection>()
                .snapshot()
                .unwrap()
                .source_failure,
            Some(notices.clone())
        );
        apply(&mut app, Some(notices));
        let reported =
            anyhow::Error::new(lianyin_share::structs::invoke::PlaybackSourceFailureReported { notice_id, failure });
        playback_invoke_command(Err::<(), _>(reported), "play_music", Some("zone-a".into())).apply(app.world_mut());
        app.world_mut().flush();
        assert_eq!(
            app.world().resource::<CapturedWarnings>().0.len(),
            1,
            "one notice, including Invoke and repeated snapshots"
        );
        for (revision, zone_id) in [(2, "zone-b"), (3, "zone-a")] {
            assert!(
                app.world_mut()
                    .resource_mut::<PlayerStateCache>()
                    .apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
                        local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
                        control_authority_revision: revision,
                        authority: ZoneControlAuthorityState::Active {
                            target: crate::zone_test_support::target(zone_id)
                        },
                        summaries: Vec::new(),
                    })
            );
            refresh_current_zone_projection_resource(app.world_mut());
            app.update();
        }
        assert_eq!(
            app.world().resource::<CapturedWarnings>().0.len(),
            1,
            "returning to the same cached notice does not report a new failure"
        );
        apply(&mut app, Some(SourceFailureProjection::default()));
        assert!(
            app.world()
                .resource::<CurrentZonePlaybackProjection>()
                .snapshot()
                .unwrap()
                .source_failure
                .as_ref()
                .unwrap()
                .notices
                .is_empty()
        );
    }
    // T2: the accepted remote cache and scheduled consumer must retain one notice
    // across frames, even when a local Zone has the same ID.
    #[test]
    fn zone_shared_control_source_failure_is_reported_once_across_frames() {
        use lianyin_share::structs::{
            player_state::{SourceFailureNotice, SourceFailureNoticeScope, SourceFailureProjection, ZoneSyncSnapshot},
            request::{PlaybackSourceCause, PlaybackSourceFailure, PlaybackSourceScope, PlaybackSourceStage},
            zone_control::{ZoneCapabilities, ZoneQueues, ZoneSharedSnapshot},
        };
        let target = crate::zone_test_support::target("same-zone");
        let mut cache = PlayerStateCache::default();
        assert!(
            cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
                local_endpoint_id: Some(
                    "ed4928c628d1c2c6eae90338905995612959273a5c63f93636c14614ac8737d1"
                        .parse()
                        .unwrap()
                ),
                control_authority_revision: 1,
                authority: ZoneControlAuthorityState::Active { target: target.clone() },
                summaries: Vec::new(),
            })
        );
        crate::zone_test_support::edit_facts(&mut cache, |facts| {
            facts
                .states_by_zone
                .insert(target.zone_id.clone(), PlayerState::default());
        });
        let snapshot = ZoneSharedSnapshot {
            target: target.clone(),
            host_runtime_epoch: uuid::Uuid::from_u128(1),
            output_levels: Default::default(),
            output_device_names: Default::default(),
            snapshot_revision: 1,
            input_id: 1,
            playback_intent: PlaybackState::Playing,
            name: "Remote room".into(),
            player: PlayerState {
                zone_id: target.zone_id.clone(),
                playback_state: Some(PlaybackState::Error),
                source_failure: Some(SourceFailureProjection {
                    notices: vec![SourceFailureNotice {
                        notice_id: uuid::Uuid::from_u128(2),
                        scope: SourceFailureNoticeScope::CommonSource,
                        failure: PlaybackSourceFailure {
                            stage: PlaybackSourceStage::Preparation,
                            scope: PlaybackSourceScope::ControllerSourceResolution,
                            cause: PlaybackSourceCause::TransportTimeout,
                        },
                    }],
                }),
                ..Default::default()
            },
            sync: ZoneSyncSnapshot {
                zone_id: target.zone_id.clone(),
                ..Default::default()
            },
            devices: Vec::new(),
            members: Vec::new(),
            overlay: None,
            caller_capabilities: ZoneCapabilities::ALL,
            workspace: ZoneQueues {
                target: target.clone(),
                revision: 1,
                queues: Vec::new(),
            },
            queues: Vec::new(),
            queue_metadata: None,
            cleanup: Vec::new(),
        };
        assert!(cache.begin_shared_observation(&target, 1));
        assert!(cache.apply_shared_snapshot(1, &snapshot));
        let mut app = App::new();
        app.insert_resource(build_i18n("en"))
            .insert_resource(cache)
            .init_resource::<CurrentZonePlaybackProjection>()
            .init_resource::<CapturedWarnings>()
            .add_plugins(ObserverPlugin)
            .add_observer(|event: On<WarningEvent>, mut warnings: ResMut<CapturedWarnings>| {
                warnings.0.push(event.i18n_key.clone());
            });
        refresh_current_zone_projection_resource(app.world_mut());
        app.update();
        app.update();
        app.update();
        assert_eq!(
            app.world().resource::<CapturedWarnings>().0,
            vec!["playback-source-common-failed"]
        );
    }
}
