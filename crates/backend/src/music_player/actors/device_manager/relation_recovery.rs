//! Per-relation orchestration. Currentness, persistence and resource ownership
//! remain with DeviceManager; this machine owns phases and one-shot scheduling.
use super::helpers::{RemoteRelationPhase, TerminalRemoteRelationCleanupProgress};
use crate::music_player::types::ProxyIncarnation;
use crate::music_player::types::RemoteRelationResumeAttempt;
use statig::prelude::*;
use uuid::Uuid;

pub(super) enum Event {
    Resume {
        request_generation: u64,
        wake_revision: u64,
    },
    Wake,
    Established {
        attach_token: Uuid,
    },
    Retryable,
    Attach,
    Attached {
        succeeded: bool,
    },
    Deactivate,
    ReleaseSession {
        actor_id: ractor::ActorId,
        incarnation: ProxyIncarnation,
    },
    SessionReleased {
        actor_id: ractor::ActorId,
        incarnation: ProxyIncarnation,
    },
    Terminal(RemoteRelationResumeAttempt),
    BeginCleanup(TerminalRemoteRelationCleanupProgress),
    AdvanceCleanup {
        expected: TerminalRemoteRelationCleanupProgress,
        next: TerminalRemoteRelationCleanupProgress,
    },
    RetryCleanup,
}

#[derive(Default)]
pub(super) struct Effects {
    pub(super) accepted: bool,
    pub(super) resume_wake: bool,
    pub(super) attach_wake: bool,
    pub(super) attach: bool,
}

#[derive(Default)]
struct RelationRecovery;

pub(super) struct RecoveryMachine(StateMachine<RelationRecovery>);

impl Default for RecoveryMachine {
    fn default() -> Self {
        Self(RelationRecovery.state_machine())
    }
}

impl RecoveryMachine {
    pub(super) fn send(&mut self, event: Event) -> Effects {
        let mut effects = Effects::default();
        self.0.handle_with_context(&event, &mut effects);
        effects
    }

    pub(super) fn phase(&self) -> RemoteRelationPhase {
        match self.0.state() {
            State::Inactive {} => RemoteRelationPhase::Inactive,
            State::AwaitingResume {
                request_generation,
                wake_revision,
                ..
            } => RemoteRelationPhase::AwaitingResume {
                request_generation: *request_generation,
                wake_revision: *wake_revision,
            },
            State::AwaitingAttach { attach_token, .. } => RemoteRelationPhase::AwaitingAttach {
                attach_token: *attach_token,
            },
            State::Active {} => RemoteRelationPhase::Active,
            State::AwaitingSessionRelease { .. } => RemoteRelationPhase::AwaitingSessionRelease,
            State::Terminal { .. } => RemoteRelationPhase::TerminalDeletePending,
        }
    }

    pub(super) fn releasing_proxy(&self) -> Option<(ractor::ActorId, ProxyIncarnation)> {
        match self.0.state() {
            State::AwaitingSessionRelease { actor_id, incarnation } => Some((*actor_id, *incarnation)),
            _ => None,
        }
    }

    pub(super) fn terminal(&self) -> Option<(&RemoteRelationResumeAttempt, TerminalRemoteRelationCleanupProgress)> {
        match self.0.state() {
            State::Terminal { attempt, progress, .. } => Some((attempt, *progress)),
            _ => None,
        }
    }
}

#[state_machine(initial = "State::inactive()")]
impl RelationRecovery {
    #[state(superstate = "recoverable")]
    fn inactive(event: &Event, context: &mut Effects) -> Outcome<State> {
        match event {
            Event::Resume {
                request_generation,
                wake_revision,
            } => {
                context.accepted = true;
                Transition(State::awaiting_resume(*request_generation, *wake_revision, false))
            }
            _ => Super,
        }
    }

    #[state(superstate = "recoverable")]
    fn awaiting_resume(
        request_generation: &mut u64,
        wake_revision: &mut u64,
        pending_wake: &mut bool,
        event: &Event,
        context: &mut Effects,
    ) -> Outcome<State> {
        let _ = (request_generation, wake_revision);
        match event {
            Event::Wake => {
                *pending_wake = true;
                Handled
            }
            Event::Retryable => {
                context.accepted = true;
                context.resume_wake = *pending_wake;
                Transition(State::inactive())
            }
            Event::Terminal(attempt) => {
                context.accepted = true;
                Transition(State::terminal(
                    attempt.clone(),
                    TerminalRemoteRelationCleanupProgress::ZoneRemoval,
                    false,
                ))
            }
            _ => Super,
        }
    }

    #[state(superstate = "recoverable")]
    fn awaiting_attach(
        attach_token: &mut Uuid,
        in_flight: &mut bool,
        pending_wake: &mut bool,
        event: &Event,
        context: &mut Effects,
    ) -> Outcome<State> {
        let _ = attach_token;
        match event {
            Event::Wake if *in_flight => {
                *pending_wake = true;
                Handled
            }
            Event::Attach if !*in_flight => {
                *in_flight = true;
                *pending_wake = false;
                context.attach = true;
                Handled
            }
            Event::Attached { succeeded } => {
                *in_flight = false;
                context.accepted = true;
                if *succeeded {
                    Transition(State::active())
                } else {
                    context.attach_wake = std::mem::take(pending_wake);
                    Handled
                }
            }
            _ => Super,
        }
    }

    #[state(superstate = "recoverable")]
    fn active() -> Outcome<State> {
        Super
    }

    #[superstate]
    fn recoverable(event: &Event, context: &mut Effects) -> Outcome<State> {
        match event {
            Event::ReleaseSession { actor_id, incarnation } => {
                context.accepted = true;
                Transition(State::awaiting_session_release(*actor_id, *incarnation))
            }
            Event::Deactivate => {
                context.accepted = true;
                Transition(State::inactive())
            }
            Event::Established { attach_token } => {
                context.accepted = true;
                Transition(State::awaiting_attach(*attach_token, false, false))
            }
            _ => Handled,
        }
    }

    // The Actor owns exactly one session for its lifetime. Its incarnation also
    // fences a later proxy. The release owner retains the session/capability;
    // this phase owns only the ordering, not a second cleanup ledger.
    #[state]
    fn awaiting_session_release(
        actor_id: &mut ractor::ActorId,
        incarnation: &mut ProxyIncarnation,
        event: &Event,
        context: &mut Effects,
    ) -> Outcome<State> {
        if let Event::SessionReleased {
            actor_id: completed,
            incarnation: completed_incarnation,
        } = event
            && actor_id == completed
            && incarnation == completed_incarnation
        {
            context.accepted = true;
            return Transition(State::inactive());
        }
        // Ordinary Wake/Deactivate cannot resume the session while post_stop
        // can still release it. Explicit replacement removes this relation.
        Handled
    }

    // Terminal cleanup is outside recoverable: a wake cannot bypass its debt.
    #[state]
    fn terminal(
        attempt: &mut RemoteRelationResumeAttempt,
        progress: &mut TerminalRemoteRelationCleanupProgress,
        in_flight: &mut bool,
        event: &Event,
        context: &mut Effects,
    ) -> Outcome<State> {
        let _ = attempt;
        match event {
            Event::BeginCleanup(expected) if !*in_flight && progress == expected => {
                *in_flight = true;
                context.accepted = true;
            }
            Event::AdvanceCleanup { expected, next } if *in_flight && progress == expected => {
                *in_flight = false;
                *progress = *next;
                context.accepted = true;
            }
            Event::RetryCleanup => {
                *in_flight = false;
                context.accepted = true;
            }
            _ => {}
        }
        Handled
    }
}
