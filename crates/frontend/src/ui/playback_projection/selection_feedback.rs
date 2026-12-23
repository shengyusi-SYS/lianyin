//! Short-lived click feedback. The authority cache is never written here.
use bevy::{ecs::world::CommandQueue, prelude::*};
use lianyin_share::structs::{
    invoke::{PlaybackAuthorityGuard, PlaybackReceipt},
    music::MusicMeta,
    player_state::{
        PlaybackBackgroundIdentity, PlaybackControlAction, PlaybackControlProjection, PlaybackPosition,
        PlaybackSelectionPhase, PlaybackSelectionProjection, PlaybackSourceProjection, PlaybackState, PlayerState,
    },
    query::PlayCursor,
    zone_control::{ZoneInputSession, ZoneTarget},
};

use super::current_zone::{CurrentZonePlaybackProjection, refresh_current_zone_projection_resource};
use crate::ui::player_state_cache::PlayerStateCache;
use crate::{invoke_sender::InvokeSender, plugin::async_task::AsyncTask};

#[derive(Clone, Debug)]
pub(super) struct PendingSelectionFeedback {
    pub id: u64,
    pub target: ZoneTarget,
    pub selection_revision: u64,
    pub accepted_input: Option<(lianyin_share::structs::zone_control::ZoneInputSession, u64)>,
    pub snapshot: PlayerState,
}

/// The user's next ordinary Queue entry outlives the temporary click feedback.
#[derive(Clone, Debug)]
pub(super) struct QueueEntryAfterSource {
    request_id: u64,
    guard: PlaybackAuthorityGuard,
    owner_input: Option<u64>,
    phase: QueueEntryPhase,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum QueueEntryPhase {
    Waiting,
    Ready,
    // An invoke error can precede the matching zone snapshot. Never block browsing on it.
    Failed,
}

impl CurrentZonePlaybackProjection {
    pub(crate) fn pending_queue_entry(&self) -> bool {
        self.queue_entry_after_source
            .as_ref()
            .is_some_and(|entry| entry.phase != QueueEntryPhase::Failed)
    }

    pub(crate) fn ready_queue_entry(&self) -> Option<u64> {
        let entry = self.queue_entry_after_source.as_ref()?;
        (entry.ready() && self.target().is_some() && self.snapshot()?.music_list_id.is_some())
            .then_some(entry.request_id)
    }

    pub(crate) fn dismiss_queue_entry(world: &mut World) {
        if let Some(mut projection) = world.get_resource_mut::<Self>()
            && projection.queue_entry_after_source.is_some()
        {
            projection.queue_entry_after_source = None;
        }
    }
}

impl QueueEntryAfterSource {
    fn ready(&self) -> bool {
        self.phase == QueueEntryPhase::Ready
    }

    pub(super) fn observe(&mut self, cache: &PlayerStateCache, state: Option<&PlayerState>) -> bool {
        if cache.current_playback_guard().as_ref() != Some(&self.guard) {
            return false;
        }
        let Some(state) = state else { return true };
        let has_entry =
            state.music_list_id.is_some() && matches!(state.play_cursor, Some(PlayCursor::ExplicitEntry { .. }));
        if self.ready() {
            return has_entry
                || state
                    .selection
                    .is_some_and(|selection| selection.phase == PlaybackSelectionPhase::Preparing);
        }
        let Some((input, selection)) = self.owner_input.zip(state.selection) else {
            return true;
        };
        if selection.request_id != input {
            return selection.request_id < input;
        }
        // The queue and cursor can be resolved before the audio source opens.
        if has_entry {
            self.phase = QueueEntryPhase::Ready;
        }
        has_entry || selection.phase == PlaybackSelectionPhase::Preparing
    }

    fn accept(&mut self, receipt: Option<&PlaybackReceipt>) -> bool {
        match receipt {
            None if self.guard.remote.is_none() => {
                if !self.ready() {
                    self.phase = QueueEntryPhase::Failed;
                }
                true
            }
            Some(PlaybackReceipt::Prepared { zone_id } | PlaybackReceipt::Handled { zone_id }) => {
                self.guard.remote.is_none() && zone_id == &self.guard.target.zone_id
            }
            Some(PlaybackReceipt::Accepted { target, receipt, .. }) if target == &self.guard.target => {
                let session = receipt.operation_id.session;
                if self.guard.remote.is_some_and(|remote| {
                    remote.host_runtime_epoch == session.host_runtime_epoch
                        && remote.membership_id == session.membership_id
                }) {
                    self.owner_input = Some(receipt.input_id);
                    true
                } else {
                    false
                }
            }
            _ => false,
        }
    }
}

type SelectionResult = (Option<PlaybackReceipt>, CommandQueue);

pub(crate) fn selection_result(
    result: anyhow::Result<PlaybackReceipt>,
    action: &'static str,
    zone_id: Option<String>,
) -> SelectionResult {
    let receipt = result.as_ref().ok().cloned();
    (
        receipt,
        crate::ui::observer::playback_failure::playback_invoke_command(result, action, zone_id),
    )
}

#[derive(Event)]
pub(crate) struct PlaybackFeedbackChanged;

#[derive(Clone, Copy)]
enum SelectionFeedbackKind {
    Play,
    Entry,
    Navigation,
}

pub(crate) fn selection_task<F, Fut>(
    commands: &mut Commands,
    guard: lianyin_share::structs::invoke::PlaybackAuthorityGuard,
    music: Option<MusicMeta>,
    task: F,
) -> AsyncTask
where
    F: FnOnce(InvokeSender) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = anyhow::Result<SelectionResult>> + Send + 'static,
{
    feedback_task(commands, guard, SelectionFeedbackKind::Play, music, task)
}

pub(crate) fn entry_selection_task<F, Fut>(
    commands: &mut Commands,
    guard: lianyin_share::structs::invoke::PlaybackAuthorityGuard,
    music: Option<MusicMeta>,
    task: F,
) -> AsyncTask
where
    F: FnOnce(InvokeSender) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = anyhow::Result<lianyin_share::structs::invoke::PlaybackReceipt>> + Send + 'static,
{
    entry_feedback_task(commands, guard, SelectionFeedbackKind::Entry, music, task)
}

fn entry_feedback_task<F, Fut>(
    commands: &mut Commands,
    guard: lianyin_share::structs::invoke::PlaybackAuthorityGuard,
    kind: SelectionFeedbackKind,
    music: Option<MusicMeta>,
    task: F,
) -> AsyncTask
where
    F: FnOnce(InvokeSender) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = anyhow::Result<lianyin_share::structs::invoke::PlaybackReceipt>> + Send + 'static,
{
    let zone = guard.target.zone_id.clone();
    feedback_task(commands, guard, kind, music, move |sender| async move {
        Ok(selection_result(task(sender).await, "select_entry", Some(zone)))
    })
}

pub(crate) fn navigation_task<F, Fut>(
    commands: &mut Commands,
    guard: lianyin_share::structs::invoke::PlaybackAuthorityGuard,
    task: F,
) -> AsyncTask
where
    F: FnOnce(InvokeSender) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = anyhow::Result<lianyin_share::structs::invoke::PlaybackReceipt>> + Send + 'static,
{
    entry_feedback_task(commands, guard, SelectionFeedbackKind::Navigation, None, task)
}

/// Resolve authority before allocating feedback or a pending library attempt.
/// Only selecting an existing entry in the controlled Zone is transport-only.
pub(crate) fn selection_guard(
    commands: &mut Commands,
    cache: Option<&PlayerStateCache>,
    entry_source: Option<&ZoneTarget>,
) -> Option<PlaybackAuthorityGuard> {
    use lianyin_share::structs::permission::Permissions;
    let Some((cache, guard)) = cache.zip(cache.and_then(PlayerStateCache::current_playback_guard)) else {
        if entry_source.is_none() {
            crate::ui::observer::playback_failure::trigger_missing_playback_zone_warning(commands);
        }
        return None;
    };
    let required = if entry_source == Some(&guard.target) {
        Permissions::ZONE_TRANSPORT
    } else {
        Permissions::ZONE_TRANSPORT | Permissions::ZONE_QUEUE_EDIT
    };
    if guard.remote.is_some() && !cache.current_action_allowed(required) {
        commands.trigger(crate::ui::ui_event::WarningEvent {
            i18n_key: "playback-zone-permission-denied".into(),
            args: Default::default(),
        });
        return None;
    }
    Some(guard)
}

fn feedback_task<F, Fut>(
    commands: &mut Commands,
    captured: lianyin_share::structs::invoke::PlaybackAuthorityGuard,
    kind: SelectionFeedbackKind,
    music: Option<MusicMeta>,
    task: F,
) -> AsyncTask
where
    F: FnOnce(InvokeSender) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = anyhow::Result<SelectionResult>> + Send + 'static,
{
    let ticket = crate::invoke_sender::reserve_playback_request();
    let id = ticket.id;
    let zone_id = Some(captured.target.zone_id.clone());
    commands.queue(move |world: &mut World| {
        let cache = world.get_resource::<crate::ui::player_state_cache::PlayerStateCache>();
        if cache
            .and_then(crate::ui::player_state_cache::PlayerStateCache::current_playback_guard)
            .as_ref()
            != Some(&captured)
        {
            return;
        }
        let target = captured.target.clone();
        let selection_revision = captured.control_authority_revision;
        let zone = target.zone_id.clone();
        let mut snapshot = cache
            .and_then(|cache| cache.effective_current_state())
            .cloned()
            .unwrap_or_default();
        let play_after_selection = !matches!(kind, SelectionFeedbackKind::Navigation)
            || super::playback_control_for_display(snapshot.playback_control, snapshot.playback_state).next_action
                == PlaybackControlAction::Pause;
        crate::playback_display::reset_player_state_metadata(&mut snapshot);
        snapshot.zone_id = zone;
        // These fields describe the requested queue selection until authority adopts its entry.
        snapshot.playback_source = Some(PlaybackSourceProjection {
            background: if music.is_some() {
                PlaybackBackgroundIdentity::Queue
            } else {
                PlaybackBackgroundIdentity::Idle
            },
            can_seek: false,
            live_program: None,
        });
        snapshot.music_id = music.as_ref().map(|music| music.id.clone());
        snapshot.music_list_id = None;
        snapshot.play_cursor = None;
        snapshot.active_working_order = None;
        snapshot.active_queue_playback_state = None;
        snapshot.title = Some(String::new());
        snapshot.artist = Some(String::new());
        snapshot.album = Some(String::new());
        snapshot.cover_hash = Some(String::new());
        snapshot.playback_position = Some(PlaybackPosition {
            total_ms: music.as_ref().map_or(0, |m| u64::from(m.duration_ms)),
            ..Default::default()
        });
        snapshot.precise_progress = None;
        if let Some(music) = music {
            snapshot = snapshot.with_music(&music);
        }
        snapshot.source_failure = Some(Default::default());
        if play_after_selection {
            snapshot.playback_state = Some(PlaybackState::Buffering);
        }
        snapshot.playback_control = Some(PlaybackControlProjection {
            next_action: if play_after_selection {
                PlaybackControlAction::Pause
            } else {
                PlaybackControlAction::Play
            },
            waiting_for_playback: play_after_selection,
        });
        snapshot.selection = Some(PlaybackSelectionProjection {
            request_id: id,
            can_navigate: !matches!(kind, SelectionFeedbackKind::Play),
            phase: PlaybackSelectionPhase::Preparing,
        });
        world.init_resource::<CurrentZonePlaybackProjection>();
        let in_queue = world
            .get_resource::<crate::router_setup::PageNavigationState>()
            .and_then(|navigation| navigation.current())
            .is_some_and(|page| {
                matches!(
                    page.route_id.as_str(),
                    crate::router_setup::R_PLAYLISTS | crate::router_setup::R_PLAYLIST_DETAIL
                )
            });
        let mut projection = world.resource_mut::<CurrentZonePlaybackProjection>();
        match kind {
            SelectionFeedbackKind::Play if !in_queue => {
                projection.queue_entry_after_source = Some(QueueEntryAfterSource {
                    request_id: id,
                    owner_input: captured.remote.is_none().then_some(id),
                    guard: captured,
                    phase: QueueEntryPhase::Waiting,
                });
            }
            SelectionFeedbackKind::Play | SelectionFeedbackKind::Entry => projection.queue_entry_after_source = None,
            SelectionFeedbackKind::Navigation => {}
        }
        projection.feedback = Some(PendingSelectionFeedback {
            id,
            target,
            selection_revision,
            accepted_input: None,
            snapshot,
        });
        refresh_current_zone_projection_resource(world);
        world.trigger(PlaybackFeedbackChanged);
    });
    AsyncTask::spawn(async move |sender| {
        let (receipt, mut queue) = match crate::invoke_sender::ordered_playback(ticket, task(sender)).await {
            Ok(result) => result,
            Err(error) => selection_result(Err(error), "selection", zone_id),
        };
        queue.push(move |world: &mut World| {
            let Some(mut projection) = world.get_resource_mut::<CurrentZonePlaybackProjection>() else {
                return;
            };
            let matches_feedback = projection.feedback.as_ref().is_some_and(|feedback| feedback.id == id);
            let matches_queue_entry = projection
                .queue_entry_after_source
                .as_ref()
                .is_some_and(|entry| entry.request_id == id);
            if !matches_feedback && !matches_queue_entry {
                return;
            }
            if matches_feedback {
                let accepted: Option<(ZoneInputSession, u64)> = match (projection.feedback.as_ref(), &receipt) {
                    (Some(feedback), Some(PlaybackReceipt::Accepted { target, receipt, .. }))
                        if &feedback.target == target =>
                    {
                        Some((receipt.operation_id.session, receipt.input_id))
                    }
                    _ => None,
                };
                if let Some(accepted) = accepted {
                    if let Some(feedback) = projection.feedback.as_mut() {
                        feedback.accepted_input = Some(accepted);
                    }
                } else {
                    projection.feedback = None;
                }
            }
            if let Some(entry) = projection.queue_entry_after_source.as_mut()
                && entry.request_id == id
                && !entry.accept(receipt.as_ref())
            {
                projection.queue_entry_after_source = None;
            }
            refresh_current_zone_projection_resource(world);
            world.trigger(PlaybackFeedbackChanged);
        });
        Ok(queue)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::player_state_cache::PlayerStateCache;
    use lianyin_share::structs::{
        invoke::{InvokeSenderTrait, Ivk, LianYinInvoke, PlaySourceContext},
        player_state::{ZoneControlAuthoritySnapshot, ZoneControlAuthorityState},
    };

    #[test]
    fn shared_zone_denied_content_preserves_playback_and_skips_invoke() {
        use lianyin_share::structs::{permission::Permissions, player_state::ZoneSyncSnapshot, zone_control::*};
        let local = crate::zone_test_support::target("room");
        let target = ZoneTarget {
            zone_id: local.zone_id.clone(),
            host_endpoint_id: "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
                .parse()
                .unwrap(),
        };
        let capabilities = ZoneCapabilities::try_from(Permissions::ZONE_TRANSPORT).unwrap();
        let mut cache = PlayerStateCache::default();
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(local.host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active { target: target.clone() },
            summaries: vec![],
        });
        cache.begin_shared_observation(&target, 1);
        cache.apply_shared_snapshot(
            1,
            &ZoneSharedSnapshot {
                workspace: ZoneQueues {
                    target: target.clone(),
                    revision: 0,
                    queues: vec![],
                },
                queue_metadata: None,
                target: target.clone(),
                host_runtime_epoch: uuid::Uuid::from_u128(2),
                output_levels: Default::default(),
                output_device_names: Default::default(),
                snapshot_revision: 1,
                input_id: 1,
                playback_intent: PlaybackState::Playing,
                name: "room".into(),
                player: PlayerState {
                    zone_id: target.zone_id.clone(),
                    title: Some("playing".into()),
                    playback_state: Some(PlaybackState::Playing),
                    ..Default::default()
                },
                sync: ZoneSyncSnapshot::default(),
                devices: vec![],
                members: vec![ZoneClientMembership {
                    endpoint_id: local.host_endpoint_id,
                    relationship_epoch: 1,
                    membership_id: uuid::Uuid::from_u128(3),
                    capabilities,
                }],
                overlay: None,
                caller_capabilities: capabilities,
                queues: vec![],
                cleanup: vec![],
            },
        );
        let mut world = World::new();
        let guard = cache.current_playback_guard().unwrap();
        assert!(selection_guard(&mut world.commands(), Some(&cache), None).is_none());
        assert_eq!(
            selection_guard(&mut world.commands(), Some(&cache), Some(&guard.target)),
            Some(guard)
        );
        assert!(selection_guard(&mut world.commands(), Some(&cache), Some(&local)).is_none());
    }

    #[tokio::test]
    async fn playback_selection_feedback_precedes_io_and_old_completion_cannot_clear_new_click() {
        let mut world = World::new();
        let mut cache = PlayerStateCache::default();
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("selection-zone"),
            },
            summaries: Vec::new(),
        });
        cache.apply_player_state_change(&PlayerState {
            zone_id: "selection-zone".into(),
            control_authority_revision: Some(1),
            title: Some("old authoritative title".into()),
            ..Default::default()
        });
        world.insert_resource(cache);
        let (ivk_tx, mut ivk_rx) = tokio::sync::mpsc::channel(4);
        let mut pending = Vec::new();
        for title in ["first click", "latest click"] {
            let music = MusicMeta {
                id: lianyin_share::structs::music::MusicId::new(),
                title: title.into(),
                duration_ms: 180_000,
                ..Default::default()
            };
            let music_id = music.id.clone();
            let expected_music = music_id.clone();
            let guard = world
                .resource::<PlayerStateCache>()
                .current_playback_guard()
                .expect("fixture authority");
            let mut task = selection_task(&mut world.commands(), guard.clone(), Some(music), async move |sender| {
                let receipt = sender
                    .play_music(LianYinInvoke {
                        selection: None,
                        music_id,
                        guard,
                        source_context: PlaySourceContext::AllSongs { music_ids: Vec::new() },
                        source_descriptor: None,
                        remote_context: None,
                    })
                    .await?;
                Ok((Some(receipt), CommandQueue::default()))
            });
            world.flush();
            let projection = world.resource::<CurrentZonePlaybackProjection>();
            assert_eq!(projection.snapshot().unwrap().title.as_deref(), Some(title));
            let snapshot = projection.snapshot().unwrap();
            assert_eq!(snapshot.music_id.as_ref(), Some(&expected_music));
            let position = snapshot.playback_position.as_ref().unwrap();
            assert_eq!((position.current_ms, position.total_ms), (0, 180_000));
            let selection = snapshot.selection.unwrap();
            assert_eq!(selection.request_id, projection.feedback.as_ref().unwrap().id);
            assert!(!selection.can_navigate);
            assert!(
                projection
                    .snapshot()
                    .unwrap()
                    .playback_control
                    .unwrap()
                    .waiting_for_playback
            );
            assert_eq!(
                world
                    .resource::<PlayerStateCache>()
                    .effective_current_state()
                    .unwrap()
                    .title
                    .as_deref(),
                Some("old authoritative title"),
                "feedback cannot publish authority"
            );
            let future = task.0.take().unwrap()(InvokeSender { ivk_tx: ivk_tx.clone() });
            pending.push(future);
        }
        let mut tasks: Vec<_> = pending.into_iter().rev().map(tokio::spawn).collect();
        tasks.reverse();
        let mut requests = Vec::new();
        for _ in 0..2 {
            let Ivk::Sequenced { sequence, request } = ivk_rx.recv().await.unwrap() else {
                panic!("ordered request")
            };
            let Ivk::LianYin(reply, _) = *request else {
                panic!("play music request")
            };
            requests.push((sequence, reply));
        }
        assert!(
            requests[0].0 < requests[1].0,
            "input order survives reverse task scheduling"
        );
        let (first, first_reply) = requests.remove(0);
        let (latest, latest_reply) = requests.remove(0);
        assert!(first < latest);
        first_reply
            .send(Ok(lianyin_share::structs::invoke::PlaybackReceipt::Prepared {
                zone_id: "selection-zone".into(),
            }))
            .unwrap();
        tasks.remove(0).await.unwrap().unwrap().apply(&mut world);
        assert_eq!(
            world
                .resource::<CurrentZonePlaybackProjection>()
                .snapshot()
                .unwrap()
                .title
                .as_deref(),
            Some("latest click")
        );
        world
            .resource_mut::<PlayerStateCache>()
            .apply_player_state_change(&PlayerState {
                zone_id: "selection-zone".into(),
                control_authority_revision: Some(1),
                selection: Some(PlaybackSelectionProjection {
                    request_id: latest,
                    can_navigate: true,
                    phase: PlaybackSelectionPhase::Preparing,
                }),
                title: Some("owner accepted title".into()),
                ..Default::default()
            });
        refresh_current_zone_projection_resource(&mut world);
        latest_reply
            .send(Ok(lianyin_share::structs::invoke::PlaybackReceipt::Prepared {
                zone_id: "selection-zone".into(),
            }))
            .unwrap();
        tasks.remove(0).await.unwrap().unwrap().apply(&mut world);
        let projection = world.resource::<CurrentZonePlaybackProjection>();
        assert!(projection.feedback.is_none());
        assert_eq!(
            projection.snapshot().unwrap().title.as_deref(),
            Some("owner accepted title")
        );

        // Reject at the Invoke response boundary; the authority projection survives.
        let guard = world
            .resource::<PlayerStateCache>()
            .current_playback_guard()
            .expect("fixture authority");
        let mut rejected = selection_task(&mut world.commands(), guard.clone(), None, async move |sender| {
            sender
                .play_music(LianYinInvoke {
                    selection: None,
                    music_id: lianyin_share::structs::music::MusicId::new(),
                    guard,
                    source_context: PlaySourceContext::AllSongs { music_ids: Vec::new() },
                    source_descriptor: None,
                    remote_context: None,
                })
                .await?;
            Ok((None, CommandQueue::default()))
        });
        world.flush();
        assert!(world.resource::<CurrentZonePlaybackProjection>().feedback.is_some());
        let invocation = rejected.0.take().unwrap()(InvokeSender { ivk_tx: ivk_tx.clone() });
        let response = async {
            let Ivk::Sequenced { request, .. } = ivk_rx.recv().await.unwrap() else {
                panic!("ordered request")
            };
            let Ivk::LianYin(reply, _) = *request else {
                panic!("play request")
            };
            reply.send(Err(anyhow::anyhow!("selection rejected"))).unwrap();
        };
        let (queue, ()) = tokio::join!(invocation, response);
        queue.unwrap().apply(&mut world);
        world.flush();
        let projection = world.resource::<CurrentZonePlaybackProjection>();
        assert!(projection.feedback.is_none());
        assert_eq!(
            projection.snapshot().unwrap().title.as_deref(),
            Some("owner accepted title")
        );

        let guard = world
            .resource::<PlayerStateCache>()
            .current_playback_guard()
            .expect("fixture authority");
        let mut switched = selection_task(&mut world.commands(), guard, None, async move |_| {
            Ok((None, CommandQueue::default()))
        });
        world
            .resource_mut::<PlayerStateCache>()
            .apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
                local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
                control_authority_revision: 2,
                authority: ZoneControlAuthorityState::Active {
                    target: ZoneTarget {
                        zone_id: "selection-zone".into(),
                        host_endpoint_id: "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
                            .parse()
                            .unwrap(),
                    },
                },
                summaries: Vec::new(),
            });
        refresh_current_zone_projection_resource(&mut world);
        world.flush();
        assert!(world.resource::<CurrentZonePlaybackProjection>().feedback.is_none());
        switched.0.take().unwrap()(InvokeSender { ivk_tx })
            .await
            .unwrap()
            .apply(&mut world);
        assert_eq!(
            world.resource::<CurrentZonePlaybackProjection>().zone_id(),
            Some("selection-zone")
        );
    }
}
