//! Shared edit identity and failures; Queue and workspace commands stay distinct.
use super::{ZoneAccessError, ZoneInputSession};
use crate::structs::music::MusicListEntryId;
use serde::{Deserialize, Serialize};

/// Compare only within the same caller/session and edit scope: one Queue or
/// the Zone workspace. Sharing this identity does not merge those sequence domains.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ZoneEditOperationId {
    pub session: ZoneInputSession,
    pub sequence: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(tag = "kind", content = "detail", rename_all = "snake_case")]
pub enum ZoneEditError {
    #[error(transparent)]
    Access(#[from] ZoneAccessError),
    #[error("Zone edit input session is no longer current")]
    SessionInvalid,
    #[error("Zone edit operation was processed but its result is no longer retained")]
    OutcomeUnavailable,
    #[error("the operation identity was reused with a different edit")]
    OperationConflict,
    #[error("Queue name changed to {current_name}")]
    NameConflict { current_name: String },
    #[error("Queue order context changed")]
    OrderContextChanged,
    #[error("Queue entry no longer exists: {entry_id}")]
    EntryMissing { entry_id: MusicListEntryId },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(tag = "kind", content = "detail", rename_all = "snake_case")]
pub enum ZoneEditInputFailure {
    #[error(transparent)]
    Rejected(ZoneEditError),
    #[error("Zone edit delivery is unconfirmed: {0}")]
    Unconfirmed(String),
    #[error("Zone edit was cancelled before sending")]
    Cancelled,
}
