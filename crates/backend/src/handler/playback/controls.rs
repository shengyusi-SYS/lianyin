//! Current-selection transport intake; execution remains in the original Zone owners.
use super::*;
use lianyin_share::structs::{invoke::*, player_state::DeviceId, zone_control::*};

enum SelectedPlaybackCommand {
    Transport(SystemMediaTransportCommand),
    SetVolume { volume: f32, output: Option<DeviceId> },
    SetLoopMode(PlaybackLoopMode),
}

impl From<SystemMediaTransportCommand> for SelectedPlaybackCommand {
    fn from(command: SystemMediaTransportCommand) -> Self {
        Self::Transport(command)
    }
}

#[cfg(not(feature = "local-preview"))]
impl Handler {
    /// Authenticated remote ingress shares the existing Handler preparation
    /// boundary; the Zone still owns admission, identity and execution.
    pub(crate) async fn receive_zone_playback_command(
        &self,
        zone_id: String,
        client: lianyin_share::EndpointId,
        request: ZoneCommandRequest,
    ) -> Result<ZoneCommandReceipt> {
        let selection = request.command.selected_entry().map(|(queue_id, entry_id, start)| {
            self.prepare_entry_start(zone_id.clone(), queue_id.clone(), entry_id.clone(), start)
                .map_err(|error| {
                    error.downcast_ref::<ZoneCommandError>().copied().unwrap_or_else(|| {
                        ZoneCommandError::Access(
                            error
                                .downcast_ref::<ZoneAccessError>()
                                .copied()
                                .unwrap_or(ZoneAccessError::HostUnavailable),
                        )
                    })
                })
        });
        self.music_player_controller
            .submit_zone_command(zone_id, client, request, selection)
            .await
    }

    pub(crate) async fn receive_zone_selection_completion(
        &self,
        zone_id: String,
        client: lianyin_share::EndpointId,
        completion: ZoneSelectionCompletion,
    ) -> Result<()> {
        let prepared = match completion.result {
            Ok(entry) => {
                anyhow::ensure!(
                    entry.target.zone_id == zone_id
                        && entry.target.host_endpoint_id.to_string() == self.local_endpoint_id(),
                    ZoneAccessError::InvalidRequest
                );
                self.existing_entry_selection(zone_id.clone(), entry.queue_id, entry.entry_id)
                    .map_err(|error| {
                        error.downcast_ref::<ZoneCommandError>().copied().unwrap_or_else(|| {
                            error
                                .downcast_ref::<ZoneAccessError>()
                                .copied()
                                .unwrap_or(ZoneAccessError::HostUnavailable)
                                .into()
                        })
                    })
            }
            Err(error) => Err(error),
        };
        self.music_player_controller
            .complete_zone_content(
                zone_id,
                crate::music_player::selection::SelectionContentId::Remote {
                    client,
                    receipt: completion.receipt,
                },
                prepared,
            )
            .await
    }
}

impl Handler {
    /// A saved peer target must never fall through to a local Zone with the same ID.
    pub(in crate::handler) fn check_zone_input_target(
        local: bool,
        remote: Option<RemoteZonePlaybackAuthority>,
    ) -> Result<()> {
        anyhow::ensure!(local == remote.is_none(), ZoneAccessError::InvalidRequest);
        #[cfg(feature = "local-preview")]
        if !local {
            return Err(Self::sharing_disabled());
        }
        Ok(())
    }

    pub async fn get_zone_playback_snapshot(
        &self,
        params: GetZonePlaybackSnapshotInvoke,
    ) -> Result<GetZonePlaybackSnapshotReturn> {
        let target = params.target;
        let local: lianyin_share::EndpointId = self.local_endpoint_id().parse()?;
        if target.host_endpoint_id == local {
            let observation = self
                .music_player_controller
                .observe_zone_shared_state(target, None, None, Vec::new())
                .await?;
            let snapshot = observation.borrow().clone()?;
            return Ok(snapshot);
        }
        self.ensure_zone_peer(target.host_endpoint_id)?;
        // An explicit read is also the post-command readback. The host takes
        // this baseline in its owner mailbox after the accepted short effect;
        // a client's observation cache can still predate that command.
        let snapshot = self
            .endpoint_or_err()?
            .request_api()
            .zone_playback_snapshot(target.clone())
            .await?;
        anyhow::ensure!(snapshot.target == target, ZoneAccessError::InvalidRequest);
        let member = snapshot
            .members
            .iter()
            .find(|member| member.endpoint_id == local)
            .ok_or(ZoneAccessError::NotMember)?;
        self.db
            .with_zone_playback_membership(&target, member.membership_id, || Ok(()))?;
        Ok(snapshot)
    }

    pub async fn control_zone_playback(&self, params: ControlZonePlaybackInvoke) -> Result<ControlZonePlaybackReturn> {
        let target = params.target.clone();
        let remote = params.remote.is_some();
        self.control_zone_playback_inner(params)
            .await
            .map_err(|error| playback_attempt_error(target, remote, error))
    }

    async fn control_zone_playback_inner(&self, params: ControlZonePlaybackInvoke) -> Result<PlaybackReceipt> {
        let input_id = self.music_player_controller.request_sequence();
        let ControlZonePlaybackInvoke {
            target,
            remote,
            command,
        } = params;
        let local: lianyin_share::EndpointId = self.local_endpoint_id().parse()?;
        Self::check_zone_input_target(target.host_endpoint_id == local, remote)?;
        if let ZoneCommand::SetVolume { volume, .. } = &command {
            anyhow::ensure!(
                volume.is_finite() && (0.0..=1.0).contains(volume),
                ZoneAccessError::InvalidRequest
            );
        }
        #[cfg(not(feature = "local-preview"))]
        if let Some(remote) = remote {
            // Do not cancel older unsent work for an already-known denied urgent action.
            // The host remains authoritative if the observation has become stale.
            if command.is_urgent()
                && let Ok(Some(snapshot)) = self
                    .music_player_controller
                    .selected_shared_snapshot(target.clone())
                    .await
                && snapshot.host_runtime_epoch == remote.host_runtime_epoch
                && snapshot
                    .members
                    .iter()
                    .any(|member| member.endpoint_id == local && member.membership_id == remote.membership_id)
            {
                anyhow::ensure!(
                    snapshot.caller_capabilities.allows(command.capability()),
                    ZoneAccessError::CapabilityDenied
                );
            }
            let api = self.endpoint_or_err()?.request_api();
            let ticket = self
                .db
                .with_zone_playback_membership(&target, remote.membership_id, || {
                    api.register_zone_input(
                        target.clone(),
                        remote.host_runtime_epoch,
                        remote.membership_id,
                        command,
                        input_id,
                    )
                })?;
            self.music_player_controller.finish_dispatch_admission();
            let receipt = api.send_zone_input(ticket, &self.db, None).await?;
            return Ok(PlaybackReceipt::Accepted {
                target,
                receipt,
                source_sharing: None,
            });
        }
        let zone_id = target.zone_id;
        // Stopping and editing a saved output level also work while every output is offline.
        if !matches!(
            command,
            ZoneCommand::Stop | ZoneCommand::SetVolume { output: Some(_), .. }
        ) {
            self.ensure_zone_exists_and_controllable(&zone_id).await?;
        }
        match command {
            // Local new-content entrances already own their original selection effect.
            ZoneCommand::SelectContent { .. } => return Err(ZoneAccessError::InvalidRequest.into()),
            ZoneCommand::SelectEntry { .. } | ZoneCommand::ResumeEntry { .. } => {
                let (queue, entry, start) = command.selected_entry().ok_or(ZoneAccessError::InvalidRequest)?;
                let selection = self.prepare_entry_start(zone_id.clone(), queue.clone(), entry.clone(), start)?;
                let revision = self
                    .db
                    .get_committed_authority_bundle()?
                    .ok_or(ZoneAccessError::StaleRevision)?
                    .snapshot
                    .control_authority_revision;
                // Direct local admission checks the revision, not current target equality.
                // Once accepted the existing SelectionGuard owns cancellation.
                let selection = selection.into_request(
                    input_id,
                    crate::music_player::input_authority::InputAuthority::LocalSelection { revision },
                );
                self.music_player_controller
                    .select_track(zone_id.clone(), selection)
                    .await?;
                return Ok(PlaybackReceipt::Prepared { zone_id });
            }
            ZoneCommand::Next => return self.zone_popup_next_music(ZonePopupNextMusicInvoke { zone_id }).await,
            ZoneCommand::Previous => return self.zone_popup_prev_music(ZonePopupPrevMusicInvoke { zone_id }).await,
            ZoneCommand::Play => {
                let state = self.music_player_controller.get_playback_state(zone_id.clone()).await?;
                self.play_direct_control_with_gate(
                    zone_id.clone(),
                    if state == PlaybackState::Paused {
                        PreciseGrantEntryPoint::PlaybackResume
                    } else {
                        PreciseGrantEntryPoint::PlaybackPlay
                    },
                )
                .await?;
            }
            ZoneCommand::Pause => self.music_player_controller.pause(zone_id.clone()).await?,
            ZoneCommand::PauseIfCurrent { entry } => {
                self.music_player_controller
                    .with_entry_intent(entry)
                    .pause(zone_id.clone())
                    .await?
            }
            ZoneCommand::Stop => self.music_player_controller.stop(zone_id.clone()).await?,
            ZoneCommand::Seek { entry, position_ms } => {
                let mut scoped = self.clone();
                scoped.music_player_controller = self.music_player_controller.with_entry_intent(entry);
                scoped
                    .seek_direct_control_with_gate(zone_id.clone(), position_ms)
                    .await?;
            }
            ZoneCommand::SetVolume { volume, output } => {
                self.music_player_controller
                    .set_volume_for(zone_id.clone(), volume, output)
                    .await?
            }
            ZoneCommand::SetLoopMode { mode } => {
                self.music_player_controller
                    .set_playback_loop_mode(zone_id.clone(), mode)
                    .await?
            }
        }
        Ok(PlaybackReceipt::Handled { zone_id })
    }

    pub async fn get_current_playback_control(&self) -> Result<GetCurrentPlaybackControlReturn> {
        let snapshot = self
            .db
            .get_committed_authority_bundle()?
            .ok_or(ZoneAccessError::StaleRevision)?
            .snapshot;
        let target = snapshot
            .authority
            .target()
            .cloned()
            .ok_or(ZoneAccessError::StaleRevision)?;
        let phase = if matches!(snapshot.authority, ZoneControlAuthorityState::Active { .. }) {
            AuthorityLifecyclePhase::Active
        } else {
            AuthorityLifecyclePhase::Frozen
        };
        let mut guard = PlaybackAuthorityGuard {
            target: target.clone(),
            control_authority_revision: snapshot.control_authority_revision,
            authority_phase: phase,
            remote: None,
        };
        let (player, input_id) = if snapshot.local_endpoint_id == Some(target.host_endpoint_id) {
            let player = self
                .player_state_with_playlist_order_view(target.zone_id.clone())
                .await?;
            let input_id = player.playback_input_id;
            (player, input_id)
        } else {
            let shared = self
                .music_player_controller
                .selected_shared_snapshot(target.clone())
                .await?
                .ok_or(ZoneAccessError::HostUnavailable)?;
            let member = shared
                .members
                .iter()
                .find(|member| Some(member.endpoint_id) == snapshot.local_endpoint_id)
                .ok_or(ZoneAccessError::NotMember)?;
            guard.remote = Some(RemoteZonePlaybackAuthority {
                host_runtime_epoch: shared.host_runtime_epoch,
                membership_id: member.membership_id,
            });
            (shared.player, Some(shared.input_id))
        };
        let entry = ZoneEntryIntent::from_player_state(&player, input_id);
        self.db.with_current_playback_selection(&guard, || Ok(()))?;
        Ok(GetCurrentPlaybackControlReturn { guard, entry, player })
    }

    #[tracing::instrument(skip_all)]
    async fn selected_playback_command(
        &self,
        guard: PlaybackAuthorityGuard,
        command: SelectedPlaybackCommand,
        system: bool,
    ) -> Result<PlaybackReceipt> {
        let result = self
            .selected_playback_command_inner(guard.clone(), command, system)
            .await;
        result.map_err(|error| playback_attempt_error(guard.target, guard.remote.is_some(), error))
    }

    async fn selected_playback_command_inner(
        &self,
        guard: PlaybackAuthorityGuard,
        command: SelectedPlaybackCommand,
        system: bool,
    ) -> Result<PlaybackReceipt> {
        #[cfg(not(feature = "local-preview"))]
        let input_id = self.music_player_controller.request_sequence();
        let snapshot = self
            .db
            .get_committed_authority_bundle()?
            .ok_or(ZoneAccessError::StaleRevision)?
            .snapshot;
        committed_authority_identity(Some(&snapshot), &guard).map_err(|_| ZoneAccessError::StaleRevision)?;
        self.db.with_current_playback_selection(&guard, || Ok(()))?;
        anyhow::ensure!(
            !matches!(
                command,
                SelectedPlaybackCommand::Transport(SystemMediaTransportCommand::SeekTo { entry: None, .. })
            ),
            ZoneAccessError::InvalidRequest
        );
        let frozen = guard.authority_phase == AuthorityLifecyclePhase::Frozen;
        if frozen
            && matches!(
                command,
                SelectedPlaybackCommand::Transport(SystemMediaTransportCommand::Pause)
            )
        {
            anyhow::ensure!(!system, PreciseCommitError::ControlPhaseBlocked);
            return Ok(PlaybackReceipt::NoopFrozen);
        }
        anyhow::ensure!(
            !(frozen
                && matches!(
                    command,
                    SelectedPlaybackCommand::Transport(SystemMediaTransportCommand::Previous)
                )),
            PreciseCommitError::ControlPhaseBlocked
        );
        let is_remote = snapshot.local_endpoint_id != Some(guard.target.host_endpoint_id);
        anyhow::ensure!(is_remote == guard.remote.is_some(), ZoneAccessError::InvalidRequest);
        let stop = matches!(
            command,
            SelectedPlaybackCommand::Transport(SystemMediaTransportCommand::Stop)
        );
        let receipt = match guard.remote {
            #[cfg(feature = "local-preview")]
            Some(_) => return Err(Self::sharing_disabled()),
            #[cfg(not(feature = "local-preview"))]
            Some(remote) => {
                let shared = self
                    .music_player_controller
                    .selected_shared_snapshot(guard.target.clone())
                    .await?;
                anyhow::ensure!(stop || shared.is_some(), ZoneAccessError::HostUnavailable);
                if let Some(shared) = &shared {
                    anyhow::ensure!(
                        shared.host_runtime_epoch == remote.host_runtime_epoch,
                        ZoneCommandError::SessionInvalid
                    );
                }
                let command = match command {
                    SelectedPlaybackCommand::SetVolume { volume, output } => ZoneCommand::SetVolume { volume, output },
                    SelectedPlaybackCommand::SetLoopMode(mode) => ZoneCommand::SetLoopMode { mode },
                    SelectedPlaybackCommand::Transport(command) => match command {
                        SystemMediaTransportCommand::Play => ZoneCommand::Play,
                        SystemMediaTransportCommand::Pause => ZoneCommand::Pause,
                        SystemMediaTransportCommand::Stop => ZoneCommand::Stop,
                        SystemMediaTransportCommand::Next => ZoneCommand::Next,
                        SystemMediaTransportCommand::Previous => ZoneCommand::Previous,
                        SystemMediaTransportCommand::SeekTo { position_ms, entry } => ZoneCommand::Seek {
                            position_ms,
                            entry: entry.ok_or(ZoneAccessError::InvalidRequest)?,
                        },
                        SystemMediaTransportCommand::Toggle => {
                            match shared.as_ref().ok_or(ZoneAccessError::HostUnavailable)?.playback_intent {
                                PlaybackState::Playing | PlaybackState::Buffering => {
                                    if frozen {
                                        anyhow::ensure!(!system, PreciseCommitError::ControlPhaseBlocked);
                                        return Ok(PlaybackReceipt::NoopFrozen);
                                    }
                                    ZoneCommand::Pause
                                }
                                PlaybackState::Paused | PlaybackState::Stopped | PlaybackState::Error => {
                                    ZoneCommand::Play
                                }
                                PlaybackState::Pausing => return Err(ZoneAccessError::HostUnavailable.into()),
                            }
                        }
                    },
                };
                if let Some(shared) = shared {
                    anyhow::ensure!(
                        shared.caller_capabilities.permissions().contains(command.capability()),
                        ZoneAccessError::CapabilityDenied
                    );
                }
                let api = self.endpoint_or_err()?.request_api();
                let ticket = self.db.with_current_playback_selection(&guard, || {
                    api.register_zone_input(
                        guard.target.clone(),
                        remote.host_runtime_epoch,
                        remote.membership_id,
                        command,
                        input_id,
                    )
                })?;
                self.music_player_controller.finish_dispatch_admission();
                let receipt = api.send_zone_input(ticket, &self.db, Some(&guard)).await?;
                PlaybackReceipt::Accepted {
                    source_sharing: None,
                    target: guard.target.clone(),
                    receipt,
                }
            }
            None => {
                let zone_id = guard.target.zone_id.clone();
                let entry = match &command {
                    SelectedPlaybackCommand::Transport(SystemMediaTransportCommand::SeekTo { entry, .. }) => {
                        entry.clone()
                    }
                    _ => None,
                };
                let mut scoped = self.clone();
                scoped.music_player_controller =
                    self.music_player_controller
                        .with_playback_guard(self.db.clone(), guard.clone(), entry);
                if system && let SelectedPlaybackCommand::Transport(command) = &command {
                    evaluate_system_media_guard(Some(&snapshot), &guard, command)
                        .map_err(|_| PreciseCommitError::ControlPhaseBlocked)?;
                }
                scoped.db.with_current_playback_selection(&guard, || Ok(()))?;
                match command {
                    SelectedPlaybackCommand::SetVolume { volume, output } => {
                        scoped
                            .music_player_controller
                            .set_volume_for(zone_id.clone(), volume, output)
                            .await?
                    }
                    SelectedPlaybackCommand::SetLoopMode(mode) => {
                        scoped
                            .music_player_controller
                            .set_playback_loop_mode(zone_id.clone(), mode)
                            .await?;
                        #[cfg(test)]
                        wait_on_handler_projection_test_gate().await;
                    }
                    SelectedPlaybackCommand::Transport(command) => match command {
                        SystemMediaTransportCommand::Play => {
                            let state = scoped
                                .music_player_controller
                                .get_playback_state(zone_id.clone())
                                .await?;
                            scoped
                                .play_with_operation_gate(
                                    zone_id.clone(),
                                    if state == PlaybackState::Paused {
                                        PreciseGrantEntryPoint::PlaybackResume
                                    } else {
                                        PreciseGrantEntryPoint::PlaybackPlay
                                    },
                                )
                                .await?;
                        }
                        SystemMediaTransportCommand::Toggle => {
                            scoped
                                .toggle_with_operation_gate(
                                    zone_id.clone(),
                                    guard.control_authority_revision,
                                    if frozen {
                                        if system {
                                            TogglePausePolicy::Reject
                                        } else {
                                            TogglePausePolicy::Ignore
                                        }
                                    } else {
                                        TogglePausePolicy::Allow
                                    },
                                )
                                .await?
                        }
                        SystemMediaTransportCommand::Pause => {
                            scoped.music_player_controller.pause(zone_id.clone()).await?
                        }
                        SystemMediaTransportCommand::Stop => {
                            scoped.music_player_controller.stop(zone_id.clone()).await?
                        }
                        SystemMediaTransportCommand::Next | SystemMediaTransportCommand::Previous => {
                            let grant = scoped
                                .precise_operation_grant(&zone_id, PreciseGrantEntryPoint::PlaybackTrackReplacement)
                                .await?;
                            if matches!(command, SystemMediaTransportCommand::Next) {
                                scoped
                                    .music_player_controller
                                    .next_with_precise_grant(zone_id.clone(), grant)
                                    .await?;
                            } else {
                                scoped
                                    .music_player_controller
                                    .previous_with_precise_grant(zone_id.clone(), grant)
                                    .await?;
                            }
                        }
                        SystemMediaTransportCommand::SeekTo { position_ms, .. } => {
                            scoped.seek_with_operation_gate(zone_id.clone(), position_ms).await?
                        }
                    },
                }
                PlaybackReceipt::Handled { zone_id }
            }
        };
        if stop
            && frozen
            && let Some(commit) = self.db.clear_frozen_zone_selection(&snapshot)?
            && commit.changed
        {
            self.emit_sender.control_authority_changed(commit.publication).await;
        }
        Ok(receipt)
    }

    pub async fn set_playback_loop_mode(&self, params: SetPlaybackLoopModeInvoke) -> Result<SetPlaybackLoopModeReturn> {
        self.selected_playback_command(params.guard, SelectedPlaybackCommand::SetLoopMode(params.mode), false)
            .await
    }

    pub async fn cycle_playback_loop_mode(
        &self,
        params: CyclePlaybackLoopModeInvoke,
    ) -> Result<CyclePlaybackLoopModeReturn> {
        let current = self.get_current_playback_control().await?;
        anyhow::ensure!(current.guard == params.guard, ZoneAccessError::StaleRevision);
        let mode = match Self::resolved_loop_mode(&current.player) {
            PlaybackLoopMode::RepeatQueue => PlaybackLoopMode::RepeatOne,
            PlaybackLoopMode::RepeatOne => PlaybackLoopMode::OneShotQueue,
            PlaybackLoopMode::OneShotQueue => PlaybackLoopMode::RepeatQueue,
        };
        self.set_playback_loop_mode(SetPlaybackLoopModeInvoke {
            guard: params.guard,
            mode,
        })
        .await
    }

    pub async fn system_media_transport(
        &self,
        params: SystemMediaTransportInvoke,
    ) -> Result<SystemMediaTransportReturn> {
        let snapshot = self.db.get_committed_authority_bundle()?.map(|bundle| bundle.snapshot);
        if let Err(reason) = committed_authority_identity(snapshot.as_ref(), &params.guard) {
            return Ok(SystemMediaTransportOutcome::Rejected { reason });
        }
        if params.guard.remote.is_none() {
            if let Err(reason) = evaluate_system_media_guard(snapshot.as_ref(), &params.guard, &params.command) {
                return Ok(SystemMediaTransportOutcome::Rejected { reason });
            }
        }
        match self
            .selected_playback_command(params.guard, params.command.into(), true)
            .await
        {
            Ok(_) => Ok(SystemMediaTransportOutcome::Accepted),
            Err(error)
                if matches!(
                    error.downcast_ref::<PreciseCommitError>(),
                    Some(PreciseCommitError::ControlPhaseBlocked)
                ) =>
            {
                Ok(SystemMediaTransportOutcome::Rejected {
                    reason: SystemMediaTransportRejectReason::PhaseBlocked,
                })
            }
            Err(error) => Err(error),
        }
    }

    pub async fn switch_play_pause_music(
        &self,
        params: SwitchPlayPauseMusicInvoke,
    ) -> Result<SwitchPlayPauseMusicReturn> {
        self.selected_playback_command(params.guard, SystemMediaTransportCommand::Toggle.into(), false)
            .await
    }
    pub async fn play_zone(&self, params: PlayZoneInvoke) -> Result<PlayZoneReturn> {
        self.selected_playback_command(params.guard, SystemMediaTransportCommand::Play.into(), false)
            .await
    }
    pub async fn pause_zone(&self, params: PauseZoneInvoke) -> Result<PauseZoneReturn> {
        self.selected_playback_command(params.guard, SystemMediaTransportCommand::Pause.into(), false)
            .await
    }
    pub async fn stop_zone(&self, params: StopZoneInvoke) -> Result<StopZoneReturn> {
        self.selected_playback_command(params.guard, SystemMediaTransportCommand::Stop.into(), false)
            .await
    }
    pub async fn prev_music(&self, params: PrevMusicInvoke) -> Result<PrevMusicReturn> {
        self.selected_playback_command(params.guard, SystemMediaTransportCommand::Previous.into(), false)
            .await
    }
    pub async fn next_music(&self, params: NextMusicInvoke) -> Result<NextMusicReturn> {
        self.selected_playback_command(params.guard, SystemMediaTransportCommand::Next.into(), false)
            .await
    }
    pub async fn seek_music(&self, params: SeekMusicInvoke) -> Result<SeekMusicReturn> {
        self.selected_playback_command(
            params.guard,
            SystemMediaTransportCommand::SeekTo {
                position_ms: params.position_ms,
                entry: params.entry,
            }
            .into(),
            false,
        )
        .await
    }
    pub async fn set_zone_volume(&self, params: SetZoneVolumeInvoke) -> Result<SetZoneVolumeReturn> {
        self.selected_playback_command(
            params.guard,
            SelectedPlaybackCommand::SetVolume {
                volume: params.volume,
                output: params.output,
            },
            false,
        )
        .await
    }
}

fn playback_attempt_error(target: ZoneTarget, remote: bool, error: anyhow::Error) -> anyhow::Error {
    if !remote || error.is::<ZoneCommandAttemptError>() || error.is::<PreciseCommitError>() {
        return error;
    }
    let failure = if let Some(failure) = error.downcast_ref::<ZoneInputFailure>() {
        failure.clone()
    } else if let Some(code) = error.downcast_ref::<ZoneCommandError>() {
        ZoneInputFailure::Rejected(*code)
    } else if let Some(code) = error.downcast_ref::<ZoneAccessError>() {
        ZoneInputFailure::Rejected((*code).into())
    } else {
        ZoneInputFailure::Unconfirmed(format!("{error:#}"))
    };
    ZoneCommandAttemptError {
        target,
        operation_id: None,
        failure,
    }
    .into()
}
