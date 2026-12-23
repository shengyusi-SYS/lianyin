use std::collections::{HashMap, HashSet};

use crate::music_player::types::{DeviceId, FrozenPreciseCursor, PreciseExecutionMapping, PreciseTeardownError};

#[derive(Debug, PartialEq, Eq)]
pub(super) enum FailedMemberDecision {
    KeepSurvivors,
    RetireExecution { recoverable: bool },
}

pub(super) fn decide_failed_member(unfenced_count: usize, all_failures_recoverable: bool) -> FailedMemberDecision {
    if unfenced_count > 0 {
        FailedMemberDecision::KeepSurvivors
    } else {
        FailedMemberDecision::RetireExecution {
            recoverable: all_failures_recoverable,
        }
    }
}

pub(super) struct CompletionFacts<'a> {
    pub operation_pending: bool,
    pub member_removal_position_ms: Option<u64>,
    pub stop_requested: bool,
    pub pending_count: usize,
    pub settling_count: usize,
    pub cursor_participants: &'a HashSet<DeviceId>,
    pub cleanup_participants: &'a HashSet<DeviceId>,
    pub boundaries: &'a HashMap<DeviceId, i64>,
    pub unproven: &'a HashSet<DeviceId>,
    pub mapping: &'a PreciseExecutionMapping,
    pub total_ms: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum CompletionDecision {
    Waiting,
    Ready(FrozenPreciseCursor),
    Failed(PreciseTeardownError),
    RetiredAfterFailure(Option<FrozenPreciseCursor>),
}

pub(super) fn decide_completion(facts: CompletionFacts<'_>) -> CompletionDecision {
    if facts.operation_pending && !facts.unproven.is_empty() {
        let mut participants = facts.unproven.iter().cloned().collect::<Vec<_>>();
        participants.sort();
        return CompletionDecision::Failed(PreciseTeardownError::ParticipantCleanupUnproven(participants));
    }
    if facts.pending_count != 0 || facts.settling_count != 0 {
        return CompletionDecision::Waiting;
    }
    let cursor = frozen_cursor(&facts);
    if !facts.operation_pending {
        return CompletionDecision::RetiredAfterFailure(cursor.ok());
    }
    if let Some(position_ms) = facts.member_removal_position_ms {
        if let Err(PreciseTeardownError::ParticipantCleanupUnproven(_)) = &cursor {
            return CompletionDecision::Failed(cursor.expect_err("resource proof was rejected"));
        }
        return CompletionDecision::Ready(cursor.unwrap_or(FrozenPreciseCursor {
            position_ms,
            presentation_boundary_zone_us: None,
        }));
    }
    if facts.stop_requested {
        if let Err(PreciseTeardownError::ParticipantCleanupUnproven(_)) = &cursor {
            return CompletionDecision::Failed(cursor.expect_err("resource proof was rejected"));
        }
        return CompletionDecision::Ready(FrozenPreciseCursor {
            position_ms: 0,
            presentation_boundary_zone_us: cursor.ok().and_then(|cursor| cursor.presentation_boundary_zone_us),
        });
    }
    match cursor {
        Ok(cursor) => CompletionDecision::Ready(cursor),
        Err(error) => CompletionDecision::Failed(error),
    }
}

fn frozen_cursor(facts: &CompletionFacts<'_>) -> Result<FrozenPreciseCursor, PreciseTeardownError> {
    let mut unproven = facts.unproven.iter().cloned().collect::<Vec<_>>();
    unproven.extend(
        facts
            .cursor_participants
            .difference(facts.cleanup_participants)
            .cloned(),
    );
    if !unproven.is_empty() {
        unproven.sort();
        unproven.dedup();
        return Err(PreciseTeardownError::ParticipantCleanupUnproven(unproven));
    }
    let mut missing_boundaries = facts
        .cursor_participants
        .iter()
        .filter(|device_id| !facts.boundaries.contains_key(*device_id))
        .cloned()
        .collect::<Vec<_>>();
    missing_boundaries.extend(
        facts
            .boundaries
            .keys()
            .filter(|device_id| !facts.cursor_participants.contains(*device_id))
            .cloned(),
    );
    if !missing_boundaries.is_empty() {
        missing_boundaries.sort();
        missing_boundaries.dedup();
        return Err(PreciseTeardownError::PresentationBoundaryUnproven(missing_boundaries));
    }
    let Some(boundary_zone_us) = facts.boundaries.values().copied().min() else {
        return Err(PreciseTeardownError::PresentationBoundaryUnproven(Vec::new()));
    };
    let Some(position_ms) = facts.mapping.position_ms(boundary_zone_us, facts.total_ms) else {
        let mut participants = facts.cursor_participants.iter().cloned().collect::<Vec<_>>();
        participants.sort();
        return Err(PreciseTeardownError::PresentationBoundaryUnproven(participants));
    };
    Ok(FrozenPreciseCursor {
        position_ms,
        presentation_boundary_zone_us: Some(boundary_zone_us),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn member_removal_preserves_position_only_after_resource_release() {
        let participants = HashSet::from(["a".to_owned()]);
        let no_unproven = HashSet::new();
        let boundaries = HashMap::new();
        let mapping = PreciseExecutionMapping {
            track_origin_position_ms: 200,
            timeline_origin_zone_us: 1_000_000,
            transport_sample_rate_hz: 48_000,
        };
        for (pending_count, unproven, expected) in [
            (1, &no_unproven, CompletionDecision::Waiting),
            (
                0,
                &participants,
                CompletionDecision::Failed(PreciseTeardownError::ParticipantCleanupUnproven(vec!["a".into()])),
            ),
            (
                0,
                &no_unproven,
                CompletionDecision::Ready(FrozenPreciseCursor {
                    position_ms: 500,
                    presentation_boundary_zone_us: None,
                }),
            ),
        ] {
            assert_eq!(
                decide_completion(CompletionFacts {
                    operation_pending: true,
                    member_removal_position_ms: Some(500),
                    stop_requested: false,
                    pending_count,
                    settling_count: 0,
                    cursor_participants: &participants,
                    cleanup_participants: &participants,
                    boundaries: &boundaries,
                    unproven,
                    mapping: &mapping,
                    total_ms: 10_000,
                }),
                expected
            );
        }
    }

    #[test]
    fn stop_needs_resource_release_but_no_presentation_sample() {
        let participants = HashSet::from(["a".to_owned()]);
        let no_unproven = HashSet::new();
        let boundaries = HashMap::new();
        let mapping = PreciseExecutionMapping {
            track_origin_position_ms: 200,
            timeline_origin_zone_us: 1_000_000,
            transport_sample_rate_hz: 48_000,
        };
        for (pending_count, unproven, stop_requested, expected) in [
            (1, &no_unproven, true, CompletionDecision::Waiting),
            (
                0,
                &participants,
                true,
                CompletionDecision::Failed(PreciseTeardownError::ParticipantCleanupUnproven(vec!["a".into()])),
            ),
            (
                0,
                &no_unproven,
                true,
                CompletionDecision::Ready(FrozenPreciseCursor {
                    position_ms: 0,
                    presentation_boundary_zone_us: None,
                }),
            ),
            (
                0,
                &no_unproven,
                false,
                CompletionDecision::Failed(PreciseTeardownError::PresentationBoundaryUnproven(vec!["a".into()])),
            ),
        ] {
            assert_eq!(
                decide_completion(CompletionFacts {
                    member_removal_position_ms: None,
                    operation_pending: true,
                    stop_requested,
                    pending_count,
                    settling_count: 0,
                    cursor_participants: &participants,
                    cleanup_participants: &participants,
                    boundaries: &boundaries,
                    unproven,
                    mapping: &mapping,
                    total_ms: 10_000,
                }),
                expected
            );
        }
    }

    #[test]
    fn failed_members_keep_survivors_or_retire_with_current_classification() {
        assert_eq!(decide_failed_member(1, false), FailedMemberDecision::KeepSurvivors);
        assert_eq!(
            decide_failed_member(0, true),
            FailedMemberDecision::RetireExecution { recoverable: true }
        );
        assert_eq!(
            decide_failed_member(0, false),
            FailedMemberDecision::RetireExecution { recoverable: false }
        );
    }

    #[test]
    fn completion_waits_for_actual_pending_or_settling() {
        let cursor = HashSet::from(["a".to_owned()]);
        let boundaries = HashMap::from([("a".to_owned(), 1_400_000)]);
        let unproven = HashSet::new();
        let mapping = PreciseExecutionMapping {
            track_origin_position_ms: 200,
            timeline_origin_zone_us: 1_000_000,
            transport_sample_rate_hz: 48_000,
        };
        for (pending_count, settling_count) in [(1, 0), (0, 1)] {
            assert_eq!(
                decide_completion(CompletionFacts {
                    member_removal_position_ms: None,
                    operation_pending: true,
                    stop_requested: false,
                    pending_count,
                    settling_count,
                    cursor_participants: &cursor,
                    cleanup_participants: &cursor,
                    boundaries: &boundaries,
                    unproven: &unproven,
                    mapping: &mapping,
                    total_ms: 10_000,
                }),
                CompletionDecision::Waiting
            );
        }
    }

    #[test]
    fn completion_uses_only_frozen_committed_boundaries() {
        let cursor = HashSet::from(["a".to_owned(), "b".to_owned()]);
        let cleanup = HashSet::from(["a".to_owned(), "b".to_owned(), "cleanup-only".to_owned()]);
        let boundaries = HashMap::from([("a".to_owned(), 1_400_000), ("b".to_owned(), 1_700_000)]);
        let unproven = HashSet::new();
        let mapping = PreciseExecutionMapping {
            track_origin_position_ms: 200,
            timeline_origin_zone_us: 1_000_000,
            transport_sample_rate_hz: 48_000,
        };
        assert_eq!(
            decide_completion(CompletionFacts {
                member_removal_position_ms: None,
                operation_pending: true,
                stop_requested: false,
                pending_count: 0,
                settling_count: 0,
                cursor_participants: &cursor,
                cleanup_participants: &cleanup,
                boundaries: &boundaries,
                unproven: &unproven,
                mapping: &mapping,
                total_ms: 10_000,
            }),
            CompletionDecision::Ready(FrozenPreciseCursor {
                position_ms: 600,
                presentation_boundary_zone_us: Some(1_400_000),
            })
        );
    }

    #[test]
    fn completion_without_cursor_or_proof_is_a_failure() {
        let cursor = HashSet::from(["a".to_owned()]);
        let no_participants = HashSet::new();
        let no_boundaries = HashMap::new();
        let mapping = PreciseExecutionMapping {
            track_origin_position_ms: 0,
            timeline_origin_zone_us: 1_000_000,
            transport_sample_rate_hz: 48_000,
        };
        assert_eq!(
            decide_completion(CompletionFacts {
                member_removal_position_ms: None,
                operation_pending: true,
                stop_requested: false,
                pending_count: 0,
                settling_count: 0,
                cursor_participants: &cursor,
                cleanup_participants: &cursor,
                boundaries: &no_boundaries,
                unproven: &cursor,
                mapping: &mapping,
                total_ms: 10_000,
            }),
            CompletionDecision::Failed(PreciseTeardownError::ParticipantCleanupUnproven(vec!["a".into()]))
        );
        assert_eq!(
            decide_completion(CompletionFacts {
                member_removal_position_ms: None,
                operation_pending: true,
                stop_requested: false,
                pending_count: 0,
                settling_count: 0,
                cursor_participants: &no_participants,
                cleanup_participants: &no_participants,
                boundaries: &no_boundaries,
                unproven: &no_participants,
                mapping: &mapping,
                total_ms: 10_000,
            }),
            CompletionDecision::Failed(PreciseTeardownError::PresentationBoundaryUnproven(Vec::new()))
        );
    }

    #[test]
    fn failure_consumes_operation_while_resources_keep_waiting() {
        let cursor = HashSet::from(["a".to_owned(), "b".to_owned()]);
        let boundaries = HashMap::new();
        let unproven = HashSet::from(["a".to_owned()]);
        let mapping = PreciseExecutionMapping {
            track_origin_position_ms: 200,
            timeline_origin_zone_us: 1_000_000,
            transport_sample_rate_hz: 48_000,
        };
        for operation_pending in [true, false] {
            let decision = decide_completion(CompletionFacts {
                member_removal_position_ms: None,
                operation_pending,
                stop_requested: false,
                pending_count: 2,
                settling_count: 1,
                cursor_participants: &cursor,
                cleanup_participants: &cursor,
                boundaries: &boundaries,
                unproven: &unproven,
                mapping: &mapping,
                total_ms: 10_000,
            });
            if operation_pending {
                assert_eq!(
                    decision,
                    CompletionDecision::Failed(PreciseTeardownError::ParticipantCleanupUnproven(vec!["a".to_owned()]))
                );
            } else {
                assert_eq!(decision, CompletionDecision::Waiting);
            }
        }
    }

    #[test]
    fn completed_cleanup_does_not_replay_a_failed_operation() {
        let cursor = HashSet::from(["a".to_owned()]);
        let unproven = HashSet::new();
        let mapping = PreciseExecutionMapping {
            track_origin_position_ms: 200,
            timeline_origin_zone_us: 1_000_000,
            transport_sample_rate_hz: 48_000,
        };
        for boundary in [None, Some(1_400_000)] {
            let boundaries = boundary
                .map(|boundary| HashMap::from([("a".to_owned(), boundary)]))
                .unwrap_or_default();
            assert_eq!(
                decide_completion(CompletionFacts {
                    member_removal_position_ms: None,
                    operation_pending: false,
                    stop_requested: false,
                    pending_count: 0,
                    settling_count: 0,
                    cursor_participants: &cursor,
                    cleanup_participants: &cursor,
                    boundaries: &boundaries,
                    unproven: &unproven,
                    mapping: &mapping,
                    total_ms: 10_000,
                }),
                CompletionDecision::RetiredAfterFailure(boundary.map(|_| FrozenPreciseCursor {
                    position_ms: 600,
                    presentation_boundary_zone_us: Some(1_400_000),
                }))
            );
        }
    }
}
