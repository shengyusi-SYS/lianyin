//! One diagnosis for direct failures, published notices, Home and the queue.
//! The Zone still owns the Play action. Only its retry wording is conditional.
use lianyin_share::structs::{
    player_state::{PlaybackControlAction, PlaybackState, PlayerState, SourceFailureNotice, SourceFailureNoticeScope},
    request::{
        PlaybackSourceCause as Cause, PlaybackSourceFailure, PlaybackSourceIo as Io, PlaybackSourceScope as Scope,
        PlaybackSourceStage as Stage,
    },
};

pub(crate) struct SourceProblem {
    pub message: &'static str,
    pub retryable: bool,
}

impl From<PlaybackSourceFailure> for SourceProblem {
    fn from(failure: PlaybackSourceFailure) -> Self {
        let (message, retryable) = match failure.cause {
            Cause::Io(Io::PermissionDenied) if matches!(failure.scope, Scope::LocalFileOpen | Scope::LocalFileRead) => {
                ("playback-source-file-denied", false)
            }
            Cause::Io(Io::PermissionDenied) | Cause::HttpStatus(401 | 403) => ("playback-source-access-denied", false),
            Cause::SourceResolutionUnavailable | Cause::Io(Io::NotFound) | Cause::HttpStatus(404 | 410) => {
                ("playback-source-unavailable", false)
            }
            Cause::HttpStatus(500..=599) => ("playback-source-service-unavailable", true),
            Cause::TransportTimeout | Cause::Io(Io::TimedOut) => ("playback-source-timeout", true),
            Cause::TransportConnection
            | Cause::Transport
            | Cause::Io(
                Io::BrokenPipe | Io::ConnectionRefused | Io::ConnectionReset | Io::ConnectionAborted | Io::NotConnected,
            ) => ("playback-source-connection-failed", true),
            Cause::Unsupported if failure.scope == Scope::InputStream && failure.stage == Stage::Read => {
                ("playback-source-webpage", false)
            }
            Cause::Unsupported | Cause::Io(Io::Unsupported) if failure.stage == Stage::Seek => {
                ("playback-source-not-seekable", false)
            }
            Cause::Unsupported | Cause::Io(Io::Unsupported) if failure.scope == Scope::Decode => {
                ("playback-source-unsupported", false)
            }
            Cause::Unsupported | Cause::Io(Io::Unsupported) => ("playback-source-unsupported-input", false),
            Cause::DecodeError | Cause::Io(Io::InvalidData) if failure.scope == Scope::Decode => {
                ("playback-source-decode", false)
            }
            Cause::DecodeError | Cause::LimitError | Cause::ResetRequired => ("playback-source-decode-stream", true),
            _ => ("playback-source-read", true),
        };
        Self { message, retryable }
    }
}

pub(crate) fn common_source_problem(state: &PlayerState) -> Option<SourceProblem> {
    source_notices(state)
        .iter()
        .find(|notice| matches!(notice.scope, SourceFailureNoticeScope::CommonSource))
        .map(|notice| notice.failure.into())
}

/// Empty notices acknowledge a previous failure without blocking the new execution.
pub(crate) fn source_notices(state: &PlayerState) -> &[SourceFailureNotice] {
    state.source_failure.as_ref().map_or(&[], |failure| &failure.notices)
}

/// An output fault may also leave Play available. Only a current, common
/// source failure gives that action the meaning of retrying the source.
pub(crate) fn can_retry_source(state: &PlayerState) -> bool {
    matches!(
        state.playback_state,
        Some(PlaybackState::Stopped | PlaybackState::Paused | PlaybackState::Error)
    ) && state
        .playback_control
        .is_some_and(|control| control.next_action == PlaybackControlAction::Play && !control.waiting_for_playback)
        && common_source_problem(state).is_some_and(|problem| problem.retryable)
}
