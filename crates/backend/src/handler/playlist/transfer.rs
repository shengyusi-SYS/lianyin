//! The caller orchestrates one copy, one host selection and (only after
//! adoption) a conditional pause. All three retain their existing owners.
use super::Handler;
use anyhow::{Result, ensure};
use futures_util::StreamExt;
use lianyin_share::{
    EndpointId,
    structs::{
        invoke::*,
        permission::Permissions,
        player_state::{PlaybackSelectionPhase, PlaybackState},
        query::PlayCursor,
        zone_control::*,
    },
};

fn remote_authority(snapshot: &ZoneSharedSnapshot, local: EndpointId) -> Result<Option<RemoteZonePlaybackAuthority>> {
    if snapshot.target.host_endpoint_id == local {
        return Ok(None);
    }
    let member = snapshot
        .members
        .iter()
        .find(|member| member.endpoint_id == local)
        .ok_or(ZoneAccessError::NotMember)?;
    Ok(Some(RemoteZonePlaybackAuthority {
        host_runtime_epoch: snapshot.host_runtime_epoch,
        membership_id: member.membership_id,
    }))
}

impl Handler {
    pub async fn transfer_zone_playback(
        &self,
        params: TransferZonePlaybackInvoke,
    ) -> Result<TransferZonePlaybackReturn> {
        let TransferZonePlaybackInvoke {
            source,
            target,
            target_input_id,
            mode,
            queue,
        } = params;
        ensure!(source.queue.target != target, ZoneAccessError::InvalidRequest);
        let local = self.local_endpoint_id().parse()?;
        let control = self.get_current_playback_control().await?;
        ensure!(
            control.guard.target == source.queue.target,
            ZoneAccessError::StaleRevision
        );
        let snapshot = |target| self.get_zone_playback_snapshot(GetZonePlaybackSnapshotInvoke { target });
        let (origin, receiver) = futures_util::future::try_join(
            Box::pin(snapshot(source.queue.target.clone())),
            Box::pin(snapshot(target.clone())),
        )
        .await?;
        ensure!(
            origin.transfer_cursor().as_ref() == Some(&source),
            ZoneCommandError::StaleEntry
        );
        ensure!(
            mode == TransferMode::Copy || origin.caller_capabilities.allows(Permissions::ZONE_TRANSPORT),
            ZoneAccessError::CapabilityDenied
        );
        ensure!(
            remote_authority(&origin, local)? == control.guard.remote,
            ZoneAccessError::StaleRevision
        );
        let remote = remote_authority(&receiver, local)?;
        let seek = origin
            .player
            .playback_source
            .as_ref()
            .is_none_or(|source| source.can_seek);
        receiver.can_receive_playback(seek)?;
        ensure!(
            receiver.input_id == target_input_id || matches!(queue, TransferQueue::Prepared(_)),
            ZoneAccessError::StaleRevision
        );

        let destination = self.receive_playback_queue(&source, &receiver, remote, queue).await?;
        // Queue submission can take time. Refresh the position, without changing
        // the occurrence or adopting a different song that has since started.
        let now = match snapshot(source.queue.target.clone()).await {
            Ok(now)
                if now.transfer_cursor().as_ref() == Some(&source)
                    && now.host_runtime_epoch == origin.host_runtime_epoch
                    && self
                        .db
                        .with_current_playback_selection(&control.guard, || Ok(()))
                        .is_ok() =>
            {
                now
            }
            Ok(_) => {
                return Ok(TransferZonePlaybackReturn {
                    destination,
                    result: TransferResult::Changed,
                });
            }
            Err(error) => {
                tracing::warn!(%error, "Could not refresh the source after receiving the queue");
                return Ok(TransferZonePlaybackReturn {
                    destination,
                    result: TransferResult::LoadFailed,
                });
            }
        };
        let paused = now.player.playback_state == Some(PlaybackState::Paused);
        let start = ZoneEntryStart {
            version: destination.version.clone(),
            position_ms: seek.then(|| {
                now.player
                    .playback_position
                    .as_ref()
                    .map_or(0, |position| position.current_ms)
            }),
            paused,
            loop_mode: now.player.loop_mode.unwrap_or_default(),
        };
        let receipt = self
            .control_zone_playback(ControlZonePlaybackInvoke {
                target: target.clone(),
                remote,
                command: ZoneCommand::ResumeEntry {
                    queue_id: destination.queue.queue_id.clone(),
                    entry_id: destination.entry_id.clone(),
                    start: Box::new(start),
                },
            })
            .await;
        let failure = match receipt {
            Ok(PlaybackReceipt::Prepared { .. }) => None,
            Ok(PlaybackReceipt::Accepted { receipt, .. }) => {
                match self.wait_for_received_entry(&destination, receipt, paused).await {
                    Ok(true) => None,
                    Ok(false) => Some(TransferResult::LoadFailed),
                    Err(error) => {
                        tracing::warn!(%error, "Could not confirm Zone handoff");
                        Some(TransferResult::Unconfirmed)
                    }
                }
            }
            Err(error) => {
                tracing::warn!(%error, "Zone rejected playback handoff after queue commit");
                let unconfirmed = error
                    .downcast_ref::<ZoneCommandAttemptError>()
                    .is_some_and(|attempt| matches!(attempt.failure, ZoneInputFailure::Unconfirmed(_)));
                Some(if unconfirmed {
                    TransferResult::Unconfirmed
                } else {
                    TransferResult::LoadFailed
                })
            }
            _ => Some(TransferResult::Unconfirmed),
        };
        if let Some(result) = failure {
            return Ok(TransferZonePlaybackReturn { destination, result });
        }

        let pause_failed = !paused
            && mode == TransferMode::Move
            && self.pause_transferred_entry(&now, control.guard.remote).await.is_err();
        // Do not take focus back from a different selection made during load.
        let selection = async {
            self.db.with_current_playback_selection(&control.guard, || Ok(()))?;
            self.set_zone_browse_queue(destination.queue.clone()).await?;
            self.set_current_zone(SetCurrentZoneInvoke { target }).await
        }
        .await;
        Ok(TransferZonePlaybackReturn {
            destination,
            result: TransferResult::Ready {
                paused,
                pause_failed,
                selection_failed: selection.is_err(),
            },
        })
    }

    async fn pause_transferred_entry(
        &self,
        origin: &ZoneSharedSnapshot,
        remote: Option<RemoteZonePlaybackAuthority>,
    ) -> Result<()> {
        let entry =
            ZoneEntryIntent::queue_background(&origin.player, origin.input_id).ok_or(ZoneCommandError::StaleEntry)?;
        self.control_zone_playback(ControlZonePlaybackInvoke {
            target: origin.target.clone(),
            remote,
            command: ZoneCommand::PauseIfCurrent { entry },
        })
        .await?;
        let after = self
            .get_zone_playback_snapshot(GetZonePlaybackSnapshotInvoke {
                target: origin.target.clone(),
            })
            .await?;
        ensure!(
            after.host_runtime_epoch == origin.host_runtime_epoch && after.playback_intent != PlaybackState::Playing,
            ZoneCommandError::StaleEntry
        );
        Ok(())
    }

    /// Remote control replies mean accepted. Use the existing owner stream's
    /// baseline and changes to observe adoption, never a polling loop.
    async fn wait_for_received_entry(
        &self,
        cursor: &TransferCursor,
        receipt: ZoneCommandReceipt,
        paused: bool,
    ) -> Result<bool> {
        let target = &cursor.queue.target;
        let expected = if paused {
            PlaybackState::Paused
        } else {
            PlaybackState::Playing
        };
        let wait = async {
            let mut events = self
                .endpoint_or_err()?
                .request_api()
                .zone_events(target.clone(), None, Vec::new(), false)
                .await?;
            while let Some(update) = events.next().await {
                let snapshot = update??;
                ensure!(
                    snapshot.target == *target
                        && snapshot.host_runtime_epoch == receipt.operation_id.session.host_runtime_epoch,
                    ZoneAccessError::StaleRevision
                );
                let player = &snapshot.player;
                let selection = player.selection.ok_or(ZoneCommandError::StaleEntry)?;
                if selection.request_id != receipt.input_id
                    || selection.phase == PlaybackSelectionPhase::SettledUncommitted
                {
                    return Ok(false);
                }
                if selection.phase == PlaybackSelectionPhase::Adopted {
                    return Ok(player.music_list_id.as_ref() == Some(&cursor.queue.queue_id)
                        && matches!(&player.play_cursor, Some(PlayCursor::ExplicitEntry { entry_id }) if entry_id == &cursor.entry_id)
                        && player.playback_state == Some(expected));
                }
            }
            Err(ZoneAccessError::HostUnavailable.into())
        };
        tokio::time::timeout(crate::music_player::selection::SOURCE_PREPARATION_TIMEOUT, wait).await?
    }

    async fn receive_playback_queue(
        &self,
        source: &TransferCursor,
        target: &ZoneSharedSnapshot,
        remote: Option<RemoteZonePlaybackAuthority>,
        queue: TransferQueue,
    ) -> Result<TransferCursor> {
        if let TransferQueue::Prepared(previous) = queue {
            ensure!(previous.queue.target == target.target, ZoneAccessError::InvalidRequest);
            return Ok(previous);
        }
        let copy_snapshot = || self.queue_copy_snapshot(source.queue.clone(), Some(source.version.clone()));
        let target = &target.workspace;
        let queue_ref = |queue_id| ZoneQueueRef {
            target: target.target.clone(),
            queue_id,
        };
        if let TransferQueue::Reuse { queue_id, version } = queue {
            // The working orders are identical for this pair of unchanged
            // snapshots. Just read the one destination occurrence we need.
            let offset = if self.media_is_local(&source.queue.target) {
                self.db
                    .get_queue_working_order_track_index(&source.queue.queue_id, &source.entry_id)?
            } else {
                let (_, state) = copy_snapshot().await?;
                state
                    .working_entry_ids
                    .iter()
                    .position(|id| id == &source.entry_id)
                    .map(|index| index as u64)
            }
            .ok_or(ZoneCommandError::StaleEntry)?;
            let page = self
                .get_zone_queue_window(GetZoneQueueWindowInvoke {
                    target: target.target.clone(),
                    queue_id: queue_id.clone(),
                    after_entry_id: None,
                    offset: u32::try_from(offset)?,
                    limit: 1,
                    expected_version: Some(version.clone()),
                })
                .await?;
            let entry = page.items.into_iter().next().ok_or(ZoneCommandError::StaleEntry)?;
            return Ok(TransferCursor {
                queue: queue_ref(queue_id),
                entry_id: entry.entry_id,
                version,
            });
        }
        let (content, mut state) = copy_snapshot().await?;
        let index = state
            .entry_ids
            .iter()
            .position(|id| id == &source.entry_id)
            .ok_or(ZoneCommandError::StaleEntry)?;
        state.current_entry_id = Some(source.entry_id.clone());
        let submission = self.prepare_zone_queue_content(content).await?;
        let append = matches!(queue, TransferQueue::Append { .. });
        let (queue, version, ids) = match queue {
            TransferQueue::New => {
                let commit = self
                    .edit_zone_workspace(
                        target.target.clone(),
                        remote,
                        target.revision,
                        ZoneWorkspaceEdit::Create {
                            source: None,
                            name: state.name.clone(),
                            content: submission,
                            copy_state: Some(state),
                        },
                    )
                    .await?
                    .receipt
                    .result?
                    .created_queue
                    .ok_or(ZoneAccessError::InvalidRequest)?;
                (queue_ref(commit.queue.id), commit.version, commit.entry_ids)
            }
            TransferQueue::Replace { queue_id, version } | TransferQueue::Append { queue_id, version } => {
                let queue = queue_ref(queue_id);
                let commit = self
                    .edit_zone_queue(
                        queue.clone(),
                        remote,
                        ZoneQueueEdit::Receive {
                            expected_version: version,
                            content: submission,
                            state: Box::new(state),
                            append,
                        },
                    )
                    .await?
                    .receipt
                    .result?;
                (
                    queue,
                    commit.version.ok_or(ZoneAccessError::InvalidRequest)?,
                    commit.inserted_entries,
                )
            }
            _ => return Err(ZoneAccessError::InvalidRequest.into()),
        };
        let entry_id = ids.get(index).cloned().ok_or(ZoneCommandError::StaleEntry)?;
        Ok(TransferCursor {
            queue,
            entry_id,
            version,
        })
    }
}
