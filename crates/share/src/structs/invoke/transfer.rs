//! Cross-region handoff. Only the current queue is copied. The receiving
//! host owns its new occurrences, selection and audio execution.
use crate::structs::{
    music::MusicListEntryId,
    permission::Permissions,
    player_state::{PlaybackBackgroundIdentity, PlaybackSelectionPhase, PlaybackState, PlayerState, ZoneSyncState},
    query::PlayCursor,
    zone_control::{ZoneQueueReadVersion, ZoneQueueRef, ZoneQueueVersionState, ZoneSharedSnapshot, ZoneTarget},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransferCursor {
    pub queue: ZoneQueueRef,
    pub version: ZoneQueueReadVersion,
    pub entry_id: MusicListEntryId,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransferQueue {
    New,
    Reuse {
        queue_id: String,
        version: ZoneQueueReadVersion,
    },
    Replace {
        queue_id: String,
        version: ZoneQueueReadVersion,
    },
    Append {
        queue_id: String,
        version: ZoneQueueReadVersion,
    },
    /// A committed edit survives a failed audio load. Retry just the selection.
    Prepared(TransferCursor),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransferMode {
    Move,
    Copy,
}

#[derive(Debug, Clone)]
pub struct TransferZonePlaybackInvoke {
    pub source: TransferCursor,
    pub target: ZoneTarget,
    pub target_input_id: u64,
    pub mode: TransferMode,
    pub queue: TransferQueue,
}

#[derive(Debug, Clone)]
pub struct TransferZonePlaybackReturn {
    pub destination: TransferCursor,
    pub result: TransferResult,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferResult {
    /// The queue was received, but the original selection changed before playback.
    Changed,
    LoadFailed,
    Unconfirmed,
    Ready {
        paused: bool,
        pause_failed: bool,
        selection_failed: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum TransferUnavailable {
    #[error("transport denied")]
    Transport,
    #[error("queue editing denied")]
    Queue,
    #[error("seeking denied")]
    Seek,
    #[error("no available output")]
    Output,
    #[error("target is frozen")]
    Frozen,
    #[error("target is preparing playback")]
    Preparing,
}

impl PlayerState {
    pub fn transferable_entry(&self) -> Option<&MusicListEntryId> {
        if self
            .playback_source
            .as_ref()
            .is_some_and(|source| source.background != PlaybackBackgroundIdentity::Queue)
            || self
                .selection
                .is_some_and(|selection| selection.phase != PlaybackSelectionPhase::Adopted)
            || !matches!(
                self.playback_state,
                Some(PlaybackState::Playing | PlaybackState::Paused)
            )
        {
            return None;
        }
        match self.play_cursor.as_ref()? {
            PlayCursor::ExplicitEntry { entry_id } => Some(entry_id),
            _ => None,
        }
    }
}

impl ZoneSharedSnapshot {
    pub fn transfer_cursor(&self) -> Option<TransferCursor> {
        let entry_id = self.player.transferable_entry()?;
        let queue_id = self.player.music_list_id.as_ref()?;
        let version = self.queues.iter().find(|item| &item.queue_id == queue_id)?;
        let ZoneQueueVersionState::Available {
            baseline_revision,
            working_order,
        } = &version.state
        else {
            return None;
        };
        Some(TransferCursor {
            queue: ZoneQueueRef {
                target: self.target.clone(),
                queue_id: queue_id.clone(),
            },
            version: ZoneQueueReadVersion {
                baseline_revision: *baseline_revision,
                working_order: working_order.clone(),
            },
            entry_id: entry_id.clone(),
        })
    }

    pub fn can_receive_playback(&self, seek: bool) -> Result<(), TransferUnavailable> {
        let caps = self.caller_capabilities;
        if !caps.allows(Permissions::ZONE_TRANSPORT) {
            return Err(TransferUnavailable::Transport);
        }
        if !caps.allows(Permissions::ZONE_QUEUE_EDIT) {
            return Err(TransferUnavailable::Queue);
        }
        if seek && !caps.allows(Permissions::ZONE_SEEK) {
            return Err(TransferUnavailable::Seek);
        }
        if self.sync.sync_state == ZoneSyncState::Frozen {
            return Err(TransferUnavailable::Frozen);
        }
        if !self
            .devices
            .iter()
            .any(|id| !self.sync.excluded_devices.iter().any(|item| &item.device_id == id))
        {
            return Err(TransferUnavailable::Output);
        }
        if self
            .player
            .selection
            .is_some_and(|selection| selection.phase == PlaybackSelectionPhase::Preparing)
        {
            return Err(TransferUnavailable::Preparing);
        }
        Ok(())
    }
}
