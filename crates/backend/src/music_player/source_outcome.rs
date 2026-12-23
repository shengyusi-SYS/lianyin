//! Translate source and I/O errors at their read boundary.
use std::io;

use lianyin_share::structs::request::{
    PlaybackSourceCause as Cause, PlaybackSourceFailure as Failure, PlaybackSourceIo as Io,
    PlaybackSourceScope as Scope, PlaybackSourceStage as Stage,
};

pub(crate) fn failure_from_error(error: &anyhow::Error) -> Option<Failure> {
    error
        .downcast_ref::<Failure>()
        .copied()
        .or_else(|| error.chain().find_map(|cause| cause.downcast_ref::<Failure>().copied()))
}

pub(super) fn external_failure_cause(error: &anyhow::Error) -> Option<Cause> {
    use crate::external_source::ExternalSourceError as Error;

    Some(match error.downcast_ref::<Error>()? {
        Error::Authentication | Error::Forbidden => Cause::Io(Io::PermissionDenied),
        Error::Missing => Cause::Io(Io::NotFound),
        Error::Unavailable | Error::VersionChanged => Cause::SourceResolutionUnavailable,
        Error::Timeout => Cause::TransportTimeout,
        Error::Connection => Cause::TransportConnection,
        Error::Transport => Cause::Transport,
        Error::HttpStatus(status) => Cause::HttpStatus(*status),
        _ => return None,
    })
}

pub(crate) fn io_failure(kind: io::ErrorKind, stage: Stage, scope: Scope) -> Failure {
    let cause = match kind {
        io::ErrorKind::NotFound => Io::NotFound,
        io::ErrorKind::PermissionDenied => Io::PermissionDenied,
        io::ErrorKind::TimedOut => Io::TimedOut,
        io::ErrorKind::BrokenPipe => Io::BrokenPipe,
        io::ErrorKind::Interrupted => Io::Interrupted,
        io::ErrorKind::ConnectionRefused => Io::ConnectionRefused,
        io::ErrorKind::ConnectionReset => Io::ConnectionReset,
        io::ErrorKind::ConnectionAborted => Io::ConnectionAborted,
        io::ErrorKind::NotConnected => Io::NotConnected,
        io::ErrorKind::InvalidData => Io::InvalidData,
        io::ErrorKind::UnexpectedEof => Io::UnexpectedEof,
        io::ErrorKind::Unsupported => Io::Unsupported,
        io::ErrorKind::Other => Io::Other,
        _ => Io::Unclassified,
    };
    Failure {
        stage,
        scope,
        cause: Cause::Io(cause),
    }
}
