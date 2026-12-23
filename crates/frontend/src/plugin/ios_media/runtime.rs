use std::sync::{Arc, Mutex};

use lianyin_share::structs::{
    emit::{ControlAuthorityChangedMsg, ControlAuthorityPublicationDisposition, Emt},
    invoke::{InvokeSenderTrait, Ivk, SystemMediaTransportCommand},
};
use tokio::sync::{mpsc, watch};

use crate::{
    invoke_sender::{InvokeSender, ordered_playback, reserve_playback_request},
    plugin::system_media::{
        authority::AuthorityIngress,
        dispatch_guarded_system_media_command,
        projection::{ArtworkRequest, ArtworkResult, NotificationSnapshot, NotificationState, NotificationUpdate},
        publish_token::{PublishToken, player_state_should_enter_publish_ingress, publish_token_matches},
    },
};

#[cfg(target_os = "ios")]
use super::session::{SessionRecovery, Trigger, current_observation, session_observation};

#[derive(Clone, Debug, Default)]
pub(crate) struct Publication {
    pub token: PublishToken,
    pub snapshot: Option<NotificationSnapshot>,
}

/// The main queue owns the receiver until its callback consumes the latest
/// publication. Returning that receiver also preserves changes during publish.
pub(super) async fn dispatch_publications(
    mut updates: watch::Receiver<Publication>,
    mut enqueue: impl FnMut(watch::Receiver<Publication>, tokio::sync::oneshot::Sender<watch::Receiver<Publication>>),
) {
    while updates.changed().await.is_ok() {
        let (done, consumed) = tokio::sync::oneshot::channel();
        enqueue(updates, done);
        let Ok(returned) = consumed.await else {
            break;
        };
        updates = returned;
    }
}

#[derive(Default)]
struct State {
    authority: AuthorityIngress,
    projection: NotificationState,
}

pub(crate) struct Runtime {
    state: Mutex<State>,
    published: watch::Sender<Publication>,
    invoke: mpsc::WeakSender<Ivk>,
    pub(super) rt: tokio::runtime::Handle,
    #[cfg(target_os = "ios")]
    pub(super) session_recovery: SessionRecovery,
}

impl Runtime {
    pub fn new(rt: tokio::runtime::Handle, invoke: &InvokeSender) -> Arc<Self> {
        let (published, _) = watch::channel(Publication::default());
        Arc::new(Self {
            state: Mutex::new(State::default()),
            published,
            invoke: invoke.ivk_tx.downgrade(),
            rt,
            #[cfg(target_os = "ios")]
            session_recovery: SessionRecovery::default(),
        })
    }

    pub fn subscribe(&self) -> watch::Receiver<Publication> {
        self.published.subscribe()
    }

    #[cfg(any(target_os = "ios", test))]
    pub fn toggle_command(&self) -> SystemMediaTransportCommand {
        if self
            .published
            .borrow()
            .snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.is_playing == Some(true) || snapshot.waiting_for_playback)
        {
            SystemMediaTransportCommand::Pause
        } else {
            SystemMediaTransportCommand::Play
        }
    }

    #[cfg(target_os = "ios")]
    pub(super) fn audio_event(self: &Arc<Self>, event: lianyin_media::ios::AudioSessionEvent) {
        use lianyin_media::ios::AudioSessionEvent;
        let headphones_disconnected = match event {
            AudioSessionEvent::Interrupted {
                observation,
                was_suspended,
            } => {
                self.reconcile_session(session_observation(observation), Trigger::Interrupted { was_suspended });
                return;
            }
            AudioSessionEvent::Ended => {
                self.reconcile_session(current_observation(), Trigger::Ended);
                return;
            }
            AudioSessionEvent::RouteChanged {
                headphones_disconnected,
            } => headphones_disconnected,
        };
        let Some(ivk_tx) = self.invoke.upgrade() else { return };
        self.rt.spawn(async move {
            let sender = InvokeSender { ivk_tx };
            // Apply the noisy policy before refreshing the route. CPAL
            // retains responsibility for invalidating a live stream.
            let noisy = if headphones_disconnected {
                sender.audio_output_became_noisy().await
            } else {
                Ok(())
            };
            let refreshed = sender.refresh_devices().await;
            if let Err(error) = noisy.and(refreshed) {
                tracing::warn!(%error, "iOS audio route change could not be applied");
            }
        });
    }

    #[cfg(target_os = "ios")]
    pub(super) fn audio_foreground(&self) {
        self.reconcile_session(current_observation(), Trigger::Foreground);
    }

    #[cfg(target_os = "ios")]
    fn reconcile_session(
        &self,
        observation: lianyin_share::structs::invoke::ReportLocalAudioSessionInvoke,
        trigger: Trigger,
    ) {
        let Some(ivk_tx) = self.invoke.upgrade() else { return };
        let recovery = self.session_recovery.clone();
        self.rt.spawn(async move {
            recovery.run(&InvokeSender { ivk_tx }, observation, trigger).await;
        });
    }

    pub fn bridge(self: &Arc<Self>, mut source: mpsc::UnboundedReceiver<Emt>) -> mpsc::UnboundedReceiver<Emt> {
        let (sender, receiver) = mpsc::unbounded_channel();
        let runtime = self.clone();
        self.rt.spawn(async move {
            loop {
                tokio::select! {
                    _ = sender.closed() => break,
                    event = source.recv() => {
                        let Some(event) = event else { break };
                        runtime.on_emit(&event);
                        if sender.send(event).is_err() { break; }
                    }
                }
            }
        });
        receiver
    }

    fn publish(&self, state: &State) {
        self.published.send_replace(Publication {
            token: state.authority.accepted_state().publish_token,
            snapshot: state.projection.full_snapshot(),
        });
    }

    fn accept_authority(&self, state: &mut State, publication: &ControlAuthorityChangedMsg) {
        let outcome = state.authority.apply(publication);
        if outcome.disposition == ControlAuthorityPublicationDisposition::Apply {
            let changed = if outcome.previous.publish_token != outcome.current.publish_token {
                state
                    .projection
                    .adopt_publish_token(outcome.current.publish_token.clone())
                    .snapshot
                    .is_some()
            } else {
                false
            };
            let capabilities_changed = state
                .projection
                .apply_capabilities(outcome.current.capabilities, &outcome.current.publish_token)
                .is_some();
            if changed || capabilities_changed {
                self.publish(state);
            }
        }
    }

    fn on_emit(self: &Arc<Self>, event: &Emt) {
        let artwork = {
            let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let update = match event {
                Emt::ControlAuthorityChanged(publication) => {
                    self.accept_authority(&mut state, publication);
                    return;
                }
                Emt::PlayerStateChanged(player) => {
                    let Some(accepted) = state.authority.apply_local_player(player) else {
                        return;
                    };
                    let token = &accepted.publish_token;
                    if accepted
                        .publication
                        .as_ref()
                        .is_some_and(|p| p.snapshot.local_zone_id().is_none())
                        || !player_state_should_enter_publish_ingress(accepted.active_zone_id.as_deref(), token, player)
                    {
                        return;
                    }
                    let adopted = state.projection.adopt_publish_token(token.clone());
                    let capabilities = state.projection.apply_capabilities(accepted.capabilities, token);
                    let mut update = state.projection.apply_player_state(player, token);
                    update.snapshot = update.snapshot.or(capabilities).or(adopted.snapshot);
                    update.artwork_request = update.artwork_request.or(adopted.artwork_request);
                    update
                }
                Emt::ZoneSyncChanged(message) => {
                    let Some(accepted) = state.authority.apply_local_sync(&message.snapshot) else {
                        return;
                    };
                    let mut update = state.projection.adopt_publish_token(accepted.publish_token.clone());
                    let capabilities = state
                        .projection
                        .apply_capabilities(accepted.capabilities, &accepted.publish_token);
                    update.snapshot = update.snapshot.or(capabilities);
                    update
                }
                Emt::MusicMetadataUpdated(metadata) => {
                    let Some(accepted) = state.authority.apply_local_metadata(&metadata.metas) else {
                        return;
                    };
                    state
                        .projection
                        .apply_music_metadata_update(&metadata.metas, &accepted.publish_token)
                }
                Emt::RemoteCoversDownloaded(downloaded) => {
                    let token = state.authority.accepted_state().publish_token;
                    state.projection.apply_remote_cover_downloaded(downloaded, &token)
                }
                Emt::ZoneSharedObservationChanged(observation) => {
                    let Some((accepted, player)) = state.authority.apply_shared_observation(observation) else {
                        return;
                    };
                    let token = &accepted.publish_token;
                    if let Some(mut player) = player {
                        let adopted = state.projection.adopt_publish_token(token.clone());
                        let capabilities = state.projection.apply_capabilities(accepted.capabilities, token);
                        player.title = Some(player.title.unwrap_or_default());
                        player.artist = Some(player.artist.unwrap_or_default());
                        player.album = Some(player.album.unwrap_or_default());
                        player.cover_hash = Some(player.cover_hash.unwrap_or_default());
                        let mut update = state.projection.apply_player_state(&player, token);
                        update.snapshot = update.snapshot.or(capabilities).or(adopted.snapshot);
                        update.artwork_request = update.artwork_request.or(adopted.artwork_request);
                        update
                    } else {
                        state.projection.clear_for_authority_change(token.clone())
                    }
                }
                _ => return,
            };
            let NotificationUpdate {
                snapshot,
                artwork_request,
            } = update;
            if snapshot.is_some() {
                self.publish(&state);
            }
            artwork_request
        };
        if let Some(request) = artwork {
            self.load_artwork(request);
        }
    }

    fn load_artwork(self: &Arc<Self>, request: ArtworkRequest) {
        let weak = Arc::downgrade(self);
        self.rt.spawn(async move {
            let hash = request.cover_hash.clone();
            let bytes = tokio::task::spawn_blocking(move || lianyin_share::load_cover_from_disk(&hash)).await;
            let Some(runtime) = weak.upgrade() else { return };
            match bytes {
                Ok(Some(artwork_bytes)) => {
                    let mut state = runtime.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    if state
                        .projection
                        .apply_artwork_result(ArtworkResult {
                            music_id: request.music_id,
                            cover_hash: request.cover_hash,
                            generation: request.generation,
                            publish_token: request.publish_token,
                            artwork_bytes,
                        })
                        .is_some()
                    {
                        runtime.publish(&state);
                    }
                }
                Ok(None) => {
                    let Some(ivk_tx) = runtime.invoke.upgrade() else { return };
                    let source = crate::playback_media::PlaybackMediaSource::from_guard(
                        request.publish_token.guard.as_ref(),
                        request.publish_token.entry.as_ref(),
                    );
                    let _ = source
                        .ensure_cover(&InvokeSender { ivk_tx }, request.cover_hash, Some(request.music_id))
                        .await;
                }
                Err(error) => tracing::warn!(%error, "iOS artwork load failed"),
            }
        });
    }

    pub fn submit_command(self: &Arc<Self>, token: PublishToken, command: SystemMediaTransportCommand) -> bool {
        let Some(ivk_tx) = self.invoke.upgrade() else {
            return false;
        };
        {
            let state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let current = state.authority.accepted_state();
            if token.authority_revision == 0 || !publish_token_matches(&current.publish_token, &token) {
                return false;
            }
        }
        let ticket = reserve_playback_request();
        let runtime = self.clone();
        self.rt.spawn(ordered_playback(ticket, async move {
            let sender = InvokeSender { ivk_tx };
            if let Err(error) = runtime.dispatch_command(sender, token, command).await {
                tracing::warn!(%error, "iOS system media command failed");
            }
        }));
        true
    }

    async fn dispatch_command(
        &self,
        sender: InvokeSender,
        token: PublishToken,
        command: SystemMediaTransportCommand,
    ) -> anyhow::Result<()> {
        #[cfg(target_os = "ios")]
        if matches!(command, SystemMediaTransportCommand::Play) {
            self.session_recovery.prepare_for_play(&sender).await;
        }
        let publication = sender.get_control_authority_snapshot().await?;
        let guard = {
            let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            self.accept_authority(&mut state, &publication);
            let accepted = state.authority.accepted_state();
            if !publish_token_matches(&accepted.publish_token, &token) {
                return Ok(());
            }
            accepted.publish_token.guard
        };
        if let Some(guard) = guard {
            dispatch_guarded_system_media_command(&sender, uuid::Uuid::now_v7(), guard, command).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lianyin_share::structs::{
        emit::ControlAuthorityChangedMsg,
        invoke::{SystemMediaTransportOutcome, SystemMediaTransportRejectReason},
        player_state::{
            PlaybackPosition, PlaybackState, PlayerState, ZoneControlAuthoritySnapshot, ZoneControlAuthorityState,
        },
    };

    fn authority(revision: u64) -> ControlAuthorityChangedMsg {
        ControlAuthorityChangedMsg {
            publication_revision: revision,
            snapshot: ZoneControlAuthoritySnapshot {
                local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
                control_authority_revision: revision,
                authority: ZoneControlAuthorityState::Active {
                    target: crate::zone_test_support::target("zone-a"),
                },
                summaries: Vec::new(),
            },
        }
    }

    #[tokio::test]
    async fn ios_media_main_dispatch_consumes_latest_and_keeps_changes_during_publication() {
        let (ivk_tx, _ivk_rx) = mpsc::channel(4);
        let runtime = Runtime::new(tokio::runtime::Handle::current(), &InvokeSender { ivk_tx });
        runtime.on_emit(&Emt::ControlAuthorityChanged(authority(1)));
        let updates = runtime.subscribe();
        let (queued, mut main) = mpsc::unbounded_channel();
        let task = tokio::spawn(dispatch_publications(updates, move |updates, done| {
            queued.send((updates, done)).unwrap();
        }));
        let publish = |position| {
            runtime.on_emit(&Emt::PlayerStateChanged(PlayerState {
                zone_id: "zone-a".into(),
                control_authority_revision: Some(1),
                music_id: Some(uuid::Uuid::from_u128(31).into()),
                playback_state: Some(PlaybackState::Paused),
                playback_position: Some(PlaybackPosition {
                    current_ms: position,
                    total_ms: 60_000,
                    ..Default::default()
                }),
                ..Default::default()
            }))
        };
        publish(1);
        let (mut callback, done) = main.recv().await.unwrap();
        for position in 2..=1_000 {
            publish(position);
        }
        assert!(main.try_recv().is_err(), "only one main callback can be queued");
        assert_eq!(
            callback.borrow_and_update().snapshot.as_ref().unwrap().position_ms,
            Some(1_000)
        );
        publish(1_001);
        done.send(callback).unwrap();
        let (mut callback, done) = main.recv().await.unwrap();
        assert_eq!(
            callback.borrow_and_update().snapshot.as_ref().unwrap().position_ms,
            Some(1_001)
        );
        done.send(callback).unwrap();
        drop(runtime);
        task.await.unwrap();
    }

    #[tokio::test]
    async fn ios_media_exact_seed_updates_entry_and_rejects_wrong_bootstrap_binding() {
        use lianyin_share::structs::{
            emit::ZoneSyncChangedMsg,
            player_state::{ZoneAuthoritySummary, ZoneSyncSnapshot, ZoneSyncState},
            query::PlayCursor,
        };
        // T1: real runtime + common reducer + publication, no UIKit, audio or artwork IO.
        let (ivk_tx, _ivk_rx) = mpsc::channel(4);
        let runtime = Runtime::new(tokio::runtime::Handle::current(), &InvokeSender { ivk_tx });
        let mut publication = authority(7);
        publication.snapshot.summaries.push(ZoneAuthoritySummary {
            zone_id: "zone-a".into(),
            sync_state: ZoneSyncState::Disabled,
            snapshot_version: Some(11),
            can_accept_controls: true,
            is_available: true,
        });
        runtime.on_emit(&Emt::ControlAuthorityChanged(publication.clone()));
        runtime.on_emit(&Emt::ZoneSyncChanged(ZoneSyncChangedMsg {
            snapshot: ZoneSyncSnapshot {
                zone_id: "zone-a".into(),
                snapshot_version: 11,
                ..Default::default()
            },
        }));
        let seed = PlayerState {
            zone_id: "zone-a".into(),
            control_authority_revision: Some(7),
            control_authority_publication_revision: Some(7),
            zone_sync_snapshot_version: Some(11),
            playback_input_id: Some(3),
            music_id: Some(uuid::Uuid::from_u128(31).into()),
            music_list_id: Some("queue-a".into()),
            play_cursor: Some(PlayCursor::ExplicitEntry {
                entry_id: uuid::Uuid::from_u128(3).into(),
            }),
            playback_state: Some(PlaybackState::Paused),
            title: Some("Accepted seed".into()),
            playback_position: Some(PlaybackPosition {
                current_ms: 1000,
                total_ms: 12_000,
                ..Default::default()
            }),
            ..Default::default()
        };
        runtime.on_emit(&Emt::PlayerStateChanged(seed.clone()));
        let published = runtime.subscribe().borrow().clone();
        assert!(
            published.snapshot.as_ref().unwrap().capabilities.seek,
            "a complete paused baseline must qualify its entry without another tick"
        );
        assert!(
            matches!(published.token.entry.as_ref(), Some(lianyin_share::structs::zone_control::ZoneEntryIntent::Queue { queue_id, .. }) if queue_id == "queue-a")
        );
        publication.publication_revision = 8;
        publication.snapshot.summaries.push(ZoneAuthoritySummary {
            zone_id: "zone-b".into(),
            sync_state: ZoneSyncState::Disabled,
            snapshot_version: Some(12),
            can_accept_controls: true,
            is_available: true,
        });
        runtime.on_emit(&Emt::ZoneSyncChanged(ZoneSyncChangedMsg {
            snapshot: ZoneSyncSnapshot {
                zone_id: "zone-b".into(),
                snapshot_version: 12,
                ..Default::default()
            },
        }));
        runtime.on_emit(&Emt::ControlAuthorityChanged(publication));
        let retained = runtime.subscribe().borrow().clone();
        assert_eq!(retained.token, published.token);
        assert_eq!(
            retained.snapshot, published.snapshot,
            "another Zone does not invalidate adopted paused content"
        );
        let mut late = seed;
        late.title = Some("Rejected stale seed".into());
        runtime.on_emit(&Emt::PlayerStateChanged(late));
        let unchanged = runtime.subscribe().borrow().clone();
        assert_eq!(unchanged.token, published.token);
        assert_eq!(
            unchanged.snapshot, published.snapshot,
            "a rejected seed cannot reach native publication"
        );
    }

    #[tokio::test]
    async fn ios_media_bridge_publishes_complete_latest_state_without_bevy_update() {
        use lianyin_share::structs::player_state::PrecisePlaybackProgress;

        let execution_id = uuid::Uuid::from_u128(2);
        let (ivk_tx, _ivk_rx) = mpsc::channel(4);
        let runtime = Runtime::new(tokio::runtime::Handle::current(), &InvokeSender { ivk_tx });
        let published = runtime.subscribe();
        let (source, receiver) = mpsc::unbounded_channel();
        let mut ui = runtime.bridge(receiver);
        source.send(Emt::ControlAuthorityChanged(authority(7))).unwrap();
        source
            .send(Emt::PlayerStateChanged(PlayerState {
                zone_id: "zone-a".into(),
                control_authority_revision: Some(7),
                playback_state: Some(PlaybackState::Playing),
                music_id: Some(uuid::Uuid::from_u128(1).into()),
                title: Some("Test tone".into()),
                precise_progress: Some(PrecisePlaybackProgress {
                    execution_id,
                    advancing: false,
                }),
                playback_position: Some(PlaybackPosition {
                    current_ms: 1000,
                    total_ms: 12_000,
                    ..Default::default()
                }),
                ..Default::default()
            }))
            .unwrap();
        for _ in 0..2 {
            ui.recv().await.unwrap();
        }
        let held = published.borrow().snapshot.clone().unwrap();
        assert_eq!(held.is_playing, Some(false));
        assert!(held.waiting_for_playback);
        assert_eq!(runtime.toggle_command(), SystemMediaTransportCommand::Pause);
        source
            .send(Emt::PlayerStateChanged(PlayerState {
                zone_id: "zone-a".into(),
                control_authority_revision: Some(7),
                precise_progress: Some(PrecisePlaybackProgress {
                    execution_id,
                    advancing: true,
                }),
                playback_position: Some(PlaybackPosition {
                    current_ms: 1000,
                    total_ms: 12_000,
                    ..Default::default()
                }),
                ..Default::default()
            }))
            .unwrap();
        // Receiving forwarded messages acknowledges bridge intake, not an ECS update.
        ui.recv().await.unwrap();
        let current = published.borrow();
        let snapshot = current
            .snapshot
            .as_ref()
            .expect("background projection must be published");
        assert_eq!(snapshot.title.as_deref(), Some("Test tone"));
        assert_eq!(snapshot.position_ms, Some(1000));
        assert_eq!(snapshot.is_playing, Some(true));
        assert!(!snapshot.waiting_for_playback);
        assert!(snapshot.version > held.version);
        assert_eq!(current.token.authority_revision, 7);
    }

    #[tokio::test]
    async fn ios_media_projects_shared_zone_and_preserves_remote_guard() {
        use lianyin_share::structs::{
            emit::{ZoneSharedObservationMsg, ZoneSharedObservationUpdate},
            player_state::ZoneSyncSnapshot,
            zone_control::{ZoneCapabilities, ZoneClientMembership, ZoneQueues, ZoneSharedSnapshot},
        };
        let (ivk_tx, _ivk_rx) = mpsc::channel(4);
        let runtime = Runtime::new(tokio::runtime::Handle::current(), &InvokeSender { ivk_tx });
        let mut target = crate::zone_test_support::target("zone-a");
        target.host_endpoint_id = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
            .parse()
            .unwrap();
        let mut publication = authority(7);
        publication.snapshot.authority = ZoneControlAuthorityState::Active { target: target.clone() };
        runtime.on_emit(&Emt::ControlAuthorityChanged(publication));
        runtime.on_emit(&Emt::ZoneSharedObservationChanged(ZoneSharedObservationMsg {
            target: target.clone(),
            generation: 1,
            update: ZoneSharedObservationUpdate::Started,
        }));
        let snapshot = ZoneSharedSnapshot {
            workspace: ZoneQueues {
                target: target.clone(),
                revision: 0,
                queues: Vec::new(),
            },
            queue_metadata: None,
            target: target.clone(),
            host_runtime_epoch: uuid::Uuid::from_u128(10),
            output_levels: Default::default(),
            output_device_names: Default::default(),
            snapshot_revision: 1,
            input_id: 4,
            playback_intent: PlaybackState::Playing,
            name: "Remote".into(),
            player: PlayerState {
                zone_id: "zone-a".into(),
                playback_state: Some(PlaybackState::Playing),
                title: Some("Remote title".into()),
                music_id: Some(uuid::Uuid::from_u128(42).into()),
                ..Default::default()
            },
            sync: ZoneSyncSnapshot {
                zone_id: "zone-a".into(),
                ..Default::default()
            },
            devices: Vec::new(),
            queues: Vec::new(),
            cleanup: Vec::new(),
            overlay: None,
            caller_capabilities: ZoneCapabilities::ALL,
            members: vec![ZoneClientMembership {
                endpoint_id: crate::zone_test_support::target("").host_endpoint_id,
                relationship_epoch: 1,
                membership_id: uuid::Uuid::from_u128(11),
                capabilities: ZoneCapabilities::ALL,
            }],
        };
        runtime.on_emit(&Emt::ZoneSharedObservationChanged(ZoneSharedObservationMsg {
            target: target.clone(),
            generation: 1,
            update: ZoneSharedObservationUpdate::Snapshot(Box::new(snapshot)),
        }));
        let published = runtime.subscribe().borrow().clone();
        assert_eq!(published.snapshot.unwrap().title.as_deref(), Some("Remote title"));
        let guard = published.token.guard.unwrap();
        assert_eq!(guard.target, target);
        assert_eq!(guard.remote.unwrap().membership_id, uuid::Uuid::from_u128(11));
    }

    #[tokio::test]
    async fn ios_media_callback_uses_ordered_guarded_transport_and_rejects_old_publication() {
        let (ivk_tx, mut ivk_rx) = mpsc::channel(4);
        let sender = InvokeSender { ivk_tx };
        let runtime = Runtime::new(tokio::runtime::Handle::current(), &sender);
        runtime.on_emit(&Emt::ControlAuthorityChanged(authority(7)));
        let token = runtime.subscribe().borrow().token.clone();
        assert!(runtime.submit_command(token.clone(), SystemMediaTransportCommand::Next));
        let request = tokio::time::timeout(std::time::Duration::from_secs(1), ivk_rx.recv())
            .await
            .unwrap()
            .unwrap();
        let Ivk::Sequenced { request, .. } = request else {
            panic!("callback must reserve playback order")
        };
        let Ivk::GetControlAuthoritySnapshot(reply) = *request else {
            panic!("refresh accepted authority before dispatch")
        };
        reply.send(Ok(authority(7))).unwrap();
        let request = tokio::time::timeout(std::time::Duration::from_secs(1), ivk_rx.recv())
            .await
            .unwrap()
            .unwrap();
        let Ivk::Sequenced { request, .. } = request else {
            panic!("transport must retain playback order")
        };
        let Ivk::SystemMediaTransport(reply, params) = *request else {
            panic!("use guarded endpoint")
        };
        assert_eq!(params.guard.target.zone_id, "zone-a");
        assert_eq!(params.guard.control_authority_revision, 7);
        assert_eq!(params.command, SystemMediaTransportCommand::Next);
        reply
            .send(Ok(SystemMediaTransportOutcome::Rejected {
                reason: SystemMediaTransportRejectReason::StaleRevision,
            }))
            .unwrap();
        runtime.on_emit(&Emt::ControlAuthorityChanged(authority(8)));
        assert!(!runtime.submit_command(token, SystemMediaTransportCommand::Next));
        assert!(ivk_rx.try_recv().is_err());
    }
}
