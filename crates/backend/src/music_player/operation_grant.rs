//! Execution grants retain one explicit origin. Internal replacement still
//! requires the original exact committed-execution proof.

use super::{
    input_authority::{AcceptedZoneCommand, InputAuthority},
    selection::SelectionGuard,
    sync::lifecycle_clock::PreciseLifecycleInstant,
    types::{
        CommittedPreciseExecution, Generation, PreciseCommitError, PreciseOperationKind, StreamId, ZoneId,
        ZoneLifetimeId,
    },
};
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreciseOperationGrant {
    zone_id: ZoneId,
    operation: PreciseOperationKind,
    origin: OperationOrigin,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum OperationOrigin {
    Input(InputAuthority),
    Selection(SelectionGuard),
    Continuation {
        revision: u64,
        scope: PreciseCommittedScope,
        lineage_nonce: Uuid,
        recovery_expires_at: Option<PreciseLifecycleInstant>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PreciseCommittedScope {
    execution_id: Uuid,
    stream_id: StreamId,
    generation: Generation,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct PreciseContinuationProof(PreciseContinuationPermit);

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct PreciseContinuationPermit {
    zone_id: ZoneId,
    authority_revision: u64,
    committed_scope: PreciseCommittedScope,
    lineage_nonce: Uuid,
    // Only an automatic restart inherits the original expiry. The Zone
    // settles it against the presented position at retirement.
    pub(super) recovery_expires_at: Option<PreciseLifecycleInstant>,
}

impl PreciseOperationGrant {
    pub(crate) fn issue(
        _issuer: &crate::handler::PreciseGrantIssuer,
        zone_id: ZoneId,
        authority_revision: u64,
        operation: PreciseOperationKind,
    ) -> Self {
        Self {
            zone_id,
            operation,
            origin: OperationOrigin::Input(InputAuthority::LocalSelection {
                revision: authority_revision,
            }),
        }
    }

    #[cfg(test)]
    pub(crate) fn issue_for_test(zone_id: ZoneId, authority_revision: u64, operation: PreciseOperationKind) -> Self {
        Self {
            zone_id,
            operation,
            origin: OperationOrigin::Input(InputAuthority::LocalSelection {
                revision: authority_revision,
            }),
        }
    }

    pub(in crate::music_player) fn for_accepted_command(
        zone_id: ZoneId,
        authority_revision: u64,
        command: AcceptedZoneCommand,
        operation: PreciseOperationKind,
    ) -> Self {
        Self {
            zone_id,
            operation,
            origin: OperationOrigin::Input(InputAuthority::AcceptedZoneCommand {
                revision: authority_revision,
                command,
            }),
        }
    }

    pub(crate) fn matches(&self, zone_id: &ZoneId, revision: u64, operation: PreciseOperationKind) -> bool {
        self.zone_id == *zone_id
            && self.operation == operation
            && match &self.origin {
                OperationOrigin::Input(InputAuthority::LocalSelection { revision: expected }) => *expected == revision,
                OperationOrigin::Input(InputAuthority::AcceptedZoneCommand { command, .. }) => !command.is_cancelled(),
                OperationOrigin::Selection(guard) => guard.zone_id == *zone_id && !guard.cancellation.is_cancelled(),
                OperationOrigin::Continuation { revision: expected, .. } => *expected == revision,
            }
    }

    pub(crate) fn matches_lifetime(&self, lifetime: ZoneLifetimeId) -> bool {
        self.input_authority()
            .and_then(InputAuthority::accepted_command)
            .is_none_or(|command| command.is_current(lifetime))
    }

    pub(crate) fn uses_current_selection_revision(&self) -> bool {
        matches!(
            self.origin,
            OperationOrigin::Input(InputAuthority::LocalSelection { .. })
        )
    }

    pub(crate) fn input_authority(&self) -> Option<&InputAuthority> {
        match &self.origin {
            OperationOrigin::Input(authority) => Some(authority),
            OperationOrigin::Selection(guard) => Some(&guard.authority),
            OperationOrigin::Continuation { .. } => None,
        }
    }

    pub(crate) fn for_selection(mut self, guard: SelectionGuard) -> Self {
        self.origin = OperationOrigin::Selection(guard);
        self
    }

    pub(in crate::music_player) fn revoke_member(
        &self,
        client: lianyin_share::EndpointId,
        membership_id: Uuid,
    ) -> bool {
        self.input_authority()
            .is_some_and(|authority| authority.revoke_member(client, membership_id))
    }

    pub(in crate::music_player) fn for_selected_track(guard: SelectionGuard) -> Self {
        Self {
            zone_id: guard.zone_id.clone(),
            operation: PreciseOperationKind::TrackReplacement,
            origin: OperationOrigin::Selection(guard),
        }
    }

    pub(crate) fn selection_guard(&self) -> Option<&SelectionGuard> {
        match &self.origin {
            OperationOrigin::Selection(guard) => Some(guard),
            _ => None,
        }
    }

    pub(crate) fn is_internal_continuation(&self) -> bool {
        matches!(self.origin, OperationOrigin::Continuation { .. })
    }

    pub(crate) fn recovery_expires_at(&self) -> Option<PreciseLifecycleInstant> {
        match self.origin {
            OperationOrigin::Continuation {
                recovery_expires_at, ..
            } => recovery_expires_at,
            _ => None,
        }
    }

    pub(crate) fn authority_revision(&self) -> u64 {
        match &self.origin {
            OperationOrigin::Input(authority) => authority.revision(),
            OperationOrigin::Selection(guard) => guard.authority.revision(),
            OperationOrigin::Continuation { revision, .. } => *revision,
        }
    }

    pub(crate) fn bind_committed_scope(
        self,
        execution_id: Uuid,
        stream_id: StreamId,
        generation: Generation,
    ) -> PreciseContinuationProof {
        let authority_revision = self.authority_revision();
        let recovery_expires_at = self.recovery_expires_at();
        let lineage_nonce = match self.origin {
            OperationOrigin::Continuation {
                scope, lineage_nonce, ..
            } => {
                debug_assert!(
                    scope.execution_id != execution_id
                        || scope.stream_id != stream_id
                        || scope.generation != generation
                );
                lineage_nonce
            }
            _ => Uuid::now_v7(),
        };
        PreciseContinuationProof(PreciseContinuationPermit {
            zone_id: self.zone_id,
            authority_revision,
            committed_scope: PreciseCommittedScope {
                execution_id,
                stream_id,
                generation,
            },
            lineage_nonce,
            recovery_expires_at,
        })
    }
}

impl PreciseContinuationProof {
    pub(crate) fn consume_for_teardown(
        self,
        zone_id: &ZoneId,
        execution: &CommittedPreciseExecution,
    ) -> Result<PreciseContinuationPermit, PreciseCommitError> {
        let permit = self.0;
        if permit.zone_id != *zone_id
            || permit.committed_scope.execution_id != execution.execution_id
            || permit.committed_scope.stream_id != execution.stream_id
            || permit.committed_scope.generation != execution.generation
            || execution.authority_revision != permit.authority_revision
        {
            return Err(PreciseCommitError::StaleExecution);
        }
        Ok(permit)
    }
}

impl PreciseContinuationPermit {
    /// An output retry borrows the original lineage until the recovery window
    /// closes or the replacement commits. Ordinary successors consume it.
    pub(crate) fn recovery_grant(
        &self,
        zone_id: &ZoneId,
        deadline: crate::music_player::types::PreciseRecoveryDeadline,
    ) -> Result<PreciseOperationGrant, PreciseCommitError> {
        if self.committed_scope.execution_id != deadline.execution_id
            || self.authority_revision != deadline.authority_revision
        {
            return Err(PreciseCommitError::StaleExecution);
        }
        self.grant(
            zone_id,
            PreciseOperationKind::TrackReplacement,
            Some(deadline.expires_at),
        )
    }

    pub(crate) fn authorize_internal_replacement(
        self,
        zone_id: &ZoneId,
        operation: PreciseOperationKind,
    ) -> Result<PreciseOperationGrant, PreciseCommitError> {
        self.grant(zone_id, operation, None)
    }

    fn grant(
        &self,
        zone_id: &ZoneId,
        operation: PreciseOperationKind,
        recovery_expires_at: Option<PreciseLifecycleInstant>,
    ) -> Result<PreciseOperationGrant, PreciseCommitError> {
        if self.zone_id != *zone_id {
            return Err(PreciseCommitError::StaleExecution);
        }
        Ok(PreciseOperationGrant {
            zone_id: zone_id.clone(),
            operation,
            origin: OperationOrigin::Continuation {
                revision: self.authority_revision,
                scope: self.committed_scope.clone(),
                lineage_nonce: self.lineage_nonce,
                recovery_expires_at,
            },
        })
    }
}
