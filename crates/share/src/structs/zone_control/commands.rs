//! Remote input identity is separate from audio execution and Queue editing.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{ZoneAccessError, ZoneQueueReadVersion};
use crate::structs::{music::MusicListEntryId, music_list::MusicListId};
use crate::structs::{
    permission::Permissions,
    player_state::{DeviceId, PlaybackLoopMode, PlayerState},
    query::PlayCursor,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ZoneInputSession {
    pub host_runtime_epoch: Uuid,
    pub session_id: Uuid,
    pub membership_id: Uuid,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenZoneInputSession {
    pub resume: Option<ZoneInputSession>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ZoneCommandDomain {
    Transport,
    Parameter,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ZoneOperationId {
    pub session: ZoneInputSession,
    pub domain: ZoneCommandDomain,
    pub sequence: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ZoneEntryIntent {
    Queue {
        queue_id: String,
        /// Reuses the existing explicit-entry / dynamic-source playback identity.
        cursor: PlayCursor,
        input_id: u64,
    },
    AudioInput {
        audio_input_id: Uuid,
        input_id: u64,
    },
}

impl ZoneEntryIntent {
    /// A live station has an occurrence even though it has no seek cursor.
    pub fn queue_background(player: &PlayerState, input_id: u64) -> Option<Self> {
        if player
            .playback_source
            .as_ref()
            .is_some_and(|source| source.background != crate::structs::player_state::PlaybackBackgroundIdentity::Queue)
        {
            return None;
        }
        Some(Self::Queue {
            queue_id: player.music_list_id.clone()?,
            cursor: player.play_cursor.clone()?,
            input_id: player.playback_entry_revision.unwrap_or(input_id),
        })
    }

    pub fn from_player_state(player: &PlayerState, input_id: Option<u64>) -> Option<Self> {
        use crate::structs::player_state::PlaybackBackgroundIdentity;

        let input_id = player
            .playback_entry_revision
            .or(input_id)
            .or(player.playback_input_id)?;
        if let Some(source) = &player.playback_source {
            if !source.can_seek {
                return None;
            }
            match source.background {
                PlaybackBackgroundIdentity::Input { id } => {
                    return Some(Self::AudioInput {
                        audio_input_id: id,
                        input_id,
                    });
                }
                PlaybackBackgroundIdentity::Idle => return None,
                PlaybackBackgroundIdentity::Queue => {}
            }
        }
        Self::queue_background(player, input_id)
    }
}

/// An explicit occurrence starts once, at the requested position. Live inputs
/// have no seek operation. A paused handoff must never start output first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZoneEntryStart {
    pub version: ZoneQueueReadVersion,
    pub position_ms: Option<u64>,
    pub paused: bool,
    pub loop_mode: PlaybackLoopMode,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ZoneCommand {
    Play,
    Pause,
    PauseIfCurrent {
        entry: ZoneEntryIntent,
    },
    Stop,
    Next,
    Previous,
    /// Accept selection before the submitting client prepares the content.
    /// Preview is display-only; its IDs never identify host catalog entries.
    SelectContent {
        preview: Option<Box<crate::structs::music::MusicMeta>>,
    },
    SelectEntry {
        queue_id: MusicListId,
        entry_id: MusicListEntryId,
    },
    ResumeEntry {
        queue_id: MusicListId,
        entry_id: MusicListEntryId,
        start: Box<ZoneEntryStart>,
    },
    Seek {
        entry: ZoneEntryIntent,
        position_ms: u64,
    },
    SetVolume {
        volume: f32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<DeviceId>,
    },
    SetLoopMode {
        mode: PlaybackLoopMode,
    },
}

impl ZoneCommand {
    pub fn selected_entry(&self) -> Option<(&MusicListId, &MusicListEntryId, Option<&ZoneEntryStart>)> {
        match self {
            Self::SelectEntry { queue_id, entry_id } => Some((queue_id, entry_id, None)),
            Self::ResumeEntry {
                queue_id,
                entry_id,
                start,
            } => Some((queue_id, entry_id, Some(start))),
            _ => None,
        }
    }

    pub fn domain(&self) -> ZoneCommandDomain {
        match self {
            Self::Seek { .. } | Self::SetVolume { .. } | Self::SetLoopMode { .. } => ZoneCommandDomain::Parameter,
            _ => ZoneCommandDomain::Transport,
        }
    }

    pub fn capability(&self) -> Permissions {
        match self {
            Self::ResumeEntry { start, .. } if start.position_ms.is_some() => {
                Permissions::ZONE_TRANSPORT | Permissions::ZONE_QUEUE_EDIT | Permissions::ZONE_SEEK
            }
            Self::SelectContent { .. } | Self::ResumeEntry { .. } => {
                Permissions::ZONE_TRANSPORT | Permissions::ZONE_QUEUE_EDIT
            }
            Self::Seek { .. } => Permissions::ZONE_SEEK,
            Self::SetVolume { .. } => Permissions::ZONE_VOLUME,
            _ => Permissions::ZONE_TRANSPORT,
        }
    }

    pub fn is_urgent(&self) -> bool {
        matches!(self, Self::Pause | Self::Stop)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ZoneCommandRequest {
    pub operation_id: ZoneOperationId,
    pub command: ZoneCommand,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(rename_all = "snake_case")]
pub enum ZoneCommandError {
    #[error(transparent)]
    Access(#[from] ZoneAccessError),
    #[error("Zone input session is no longer current")]
    SessionInvalid,
    #[error("Zone operation was processed but its result is no longer retained")]
    OutcomeUnavailable,
    #[error("Zone playback entry or intent changed")]
    StaleEntry,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZoneCommandReceipt {
    pub operation_id: ZoneOperationId,
    /// The existing host input identity, never the remote sequence number.
    pub input_id: u64,
}

/// Continue an accepted content selection; never a second transport input.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ZoneSelectionCompletion {
    pub receipt: ZoneCommandReceipt,
    pub result: Result<super::ZoneEntryRef, ZoneCommandError>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(tag = "kind", content = "detail", rename_all = "snake_case")]
pub enum ZoneInputFailure {
    #[error(transparent)]
    Rejected(#[from] ZoneCommandError),
    #[error("Zone command delivery is unconfirmed: {0}")]
    Unconfirmed(String),
    #[error("Zone command was cancelled before sending")]
    Cancelled,
    #[error("the preceding Zone command was not confirmed accepted")]
    PredecessorUnconfirmed,
}

/// An unknown delivery outcome never authorizes automatic replay.
#[derive(Debug, thiserror::Error)]
#[error("{failure}")]
pub struct ZoneCommandAttemptError {
    pub target: super::ZoneTarget,
    pub operation_id: Option<ZoneOperationId>,
    pub failure: ZoneInputFailure,
}

#[cfg(test)]
mod audio_input_tests {
    use super::*;
    use crate::structs::player_state::{PlaybackBackgroundIdentity, PlaybackSourceProjection};

    #[test]
    fn zone_audio_input_seek_keeps_queue_wire_contract() {
        let legacy = serde_json::json!({
            "queue_id": "queue-a",
            "cursor": {"ExplicitEntry": {"entry_id": "00000000-0000-0000-0000-000000000001"}},
            "input_id": 7
        });
        let entry = ZoneEntryIntent::Queue {
            queue_id: "queue-a".into(),
            cursor: PlayCursor::ExplicitEntry {
                entry_id: Uuid::from_u128(1).into(),
            },
            input_id: 7,
        };
        assert_eq!(serde_json::to_value(&entry).unwrap(), legacy);
        assert_eq!(serde_json::from_value::<ZoneEntryIntent>(legacy).unwrap(), entry);
    }

    #[test]
    fn zone_audio_input_seek_uses_file_identity_and_disables_live_seek() {
        let id = Uuid::from_u128(17);
        let mut player = PlayerState {
            music_list_id: Some("retained-queue".into()),
            play_cursor: Some(PlayCursor::ExplicitEntry {
                entry_id: Uuid::from_u128(1).into(),
            }),
            playback_source: Some(PlaybackSourceProjection {
                background: PlaybackBackgroundIdentity::Input { id },
                can_seek: true,
                live_program: None,
            }),
            ..Default::default()
        };
        let intent = ZoneEntryIntent::from_player_state(&player, Some(7));
        assert_eq!(
            intent,
            Some(ZoneEntryIntent::AudioInput {
                audio_input_id: id,
                input_id: 7
            })
        );
        assert_eq!(
            ZoneEntryIntent::from_player_state(&player, Some(8)),
            Some(ZoneEntryIntent::AudioInput {
                audio_input_id: id,
                input_id: 8
            })
        );
        player.playback_source.as_mut().unwrap().background = PlaybackBackgroundIdentity::Input {
            id: Uuid::from_u128(18),
        };
        assert_eq!(
            ZoneEntryIntent::from_player_state(&player, Some(7)),
            Some(ZoneEntryIntent::AudioInput {
                audio_input_id: Uuid::from_u128(18),
                input_id: 7
            })
        );
        player.playback_source.as_mut().unwrap().can_seek = false;
        assert_eq!(ZoneEntryIntent::from_player_state(&player, Some(7)), None);
    }
}
