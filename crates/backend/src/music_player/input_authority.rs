//! Provenance of an explicit input after its original owner accepts it.
//! This is neither an ACL store nor a second playback scheduler.

use lianyin_share::EndpointId;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::types::ZoneLifetimeId;

#[derive(Clone, Debug)]
pub(crate) struct AcceptedZoneCommand {
    pub(crate) input_id: u64,
    lifetime: ZoneLifetimeId,
    client: EndpointId,
    membership_id: Uuid,
    cancellation: CancellationToken,
}

impl AcceptedZoneCommand {
    pub(in crate::music_player) fn new(
        input_id: u64,
        lifetime: ZoneLifetimeId,
        client: EndpointId,
        membership_id: Uuid,
    ) -> Self {
        Self {
            input_id,
            lifetime,
            client,
            membership_id,
            cancellation: CancellationToken::new(),
        }
    }

    pub(crate) fn belongs_to(&self, client: EndpointId, membership_id: Uuid) -> bool {
        self.client == client && self.membership_id == membership_id
    }

    pub(crate) fn is_current(&self, lifetime: ZoneLifetimeId) -> bool {
        self.lifetime == lifetime && !self.cancellation.is_cancelled()
    }

    pub(crate) fn cancel(&self) {
        self.cancellation.cancel();
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.cancellation.is_cancelled()
    }

    pub(crate) fn preparation_token(&self) -> CancellationToken {
        self.cancellation.child_token()
    }
}

impl PartialEq for AcceptedZoneCommand {
    fn eq(&self, other: &Self) -> bool {
        self.input_id == other.input_id
            && self.lifetime == other.lifetime
            && self.client == other.client
            && self.membership_id == other.membership_id
    }
}
impl Eq for AcceptedZoneCommand {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum InputAuthority {
    LocalSelection {
        revision: u64,
    },
    AcceptedZoneCommand {
        revision: u64,
        command: AcceptedZoneCommand,
    },
}

impl From<u64> for InputAuthority {
    fn from(revision: u64) -> Self {
        Self::LocalSelection { revision }
    }
}

impl InputAuthority {
    pub(crate) fn revoke_member(&self, client: EndpointId, membership_id: Uuid) -> bool {
        if let Some(command) = self
            .accepted_command()
            .filter(|command| command.belongs_to(client, membership_id))
        {
            command.cancel();
            true
        } else {
            false
        }
    }

    pub(crate) fn revision(&self) -> u64 {
        match self {
            Self::LocalSelection { revision } | Self::AcceptedZoneCommand { revision, .. } => *revision,
        }
    }

    pub(crate) fn accepted_command(&self) -> Option<&AcceptedZoneCommand> {
        match self {
            Self::AcceptedZoneCommand { command, .. } => Some(command),
            Self::LocalSelection { .. } => None,
        }
    }

    pub(crate) fn is_current(&self, lifetime: ZoneLifetimeId, revision: u64) -> bool {
        match self {
            Self::LocalSelection { revision: expected } => *expected == revision,
            Self::AcceptedZoneCommand { command, .. } => command.is_current(lifetime),
        }
    }

    pub(crate) fn preparation_token(&self) -> CancellationToken {
        self.accepted_command()
            .map_or_else(CancellationToken::new, AcceptedZoneCommand::preparation_token)
    }
}
