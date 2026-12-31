//! Resolve one authorized finite file before choosing how to read its bytes.

use std::{fs::File, io, path::Path};

use lianyin_share::structs::{
    request::{PlaybackSourceFailure as Failure, PlaybackSourceScope as Scope, PlaybackSourceStage as Stage},
    resource::ResourceReadConstraint,
};
use symphonia::core::io::MediaSource;
use tokio_util::sync::CancellationToken;

use crate::{
    db::AppDb,
    music_player::{
        file_range::RangeTarget,
        http_range_reader::{DirectReadReaderCancelReason, HttpRangeReader, ReaderCancelHandle, SourceWorkerTasks},
        local_resource::open_local_file,
        source_outcome::{failure_from_error, io_failure},
        types::{LoadSource, RemoteAudioTarget},
    },
};

use super::decode::AudioSourceError;

pub(super) struct OpenedMedia {
    pub(super) source: Box<dyn MediaSource>,
    pub(super) reader_cancel: Option<ReaderCancelHandle>,
    pub(super) scope: Scope,
}

pub(crate) struct FileSource {
    pub(crate) source: LoadSource,
    pub(super) range: Option<(RangeTarget, ResourceReadConstraint, u64)>,
    pub(super) scope: Scope,
}

impl FileSource {
    /// A host selection has its own lifetime even when it cannot validate
    /// bytes across responses. Standalone readers still need a pinned version.
    pub(super) fn can_retain_decoder(&self) -> bool {
        match &self.range {
            Some((RangeTarget::SharedPlayback(download), ..)) => download.available(),
            _ => self.has_reusable_version(),
        }
    }

    pub(super) fn has_reusable_version(&self) -> bool {
        self.range.as_ref().is_some_and(|(source, identity, length)| {
            source.version_pinned(identity, *length)
                && match source {
                    RangeTarget::External { db, target } => db
                        .external_resource_qualifies(&target.music_id, target.instance_id, identity)
                        .unwrap_or(false),
                    RangeTarget::SharedPlayback(download) => download.available(),
                    _ => true,
                }
        })
    }

    pub(crate) async fn resolve(
        mut source: LoadSource,
        lifetime: &CancellationToken,
    ) -> Result<Self, AudioSourceError> {
        let (range, scope) = match &mut source {
            LoadSource::QueueAudio { .. } => return Err(AudioSourceError::UnsupportedFormat),
            LoadSource::LocalFile {
                acquisition: Some(download),
                ..
            } if download.is_folder() => (
                Some((
                    RangeTarget::SharedPlayback(download.clone()),
                    download.resource().clone(),
                    download.length(),
                )),
                Scope::LocalFileRead,
            ),
            LoadSource::LocalFile { .. } => (None, Scope::LocalFileRead),
            #[cfg(feature = "local-preview")]
            LoadSource::RemoteStream { target, .. } => {
                let _ = lifetime;
                return Err(Failure {
                    stage: Stage::Preparation,
                    scope: match target {
                        RemoteAudioTarget::Library { .. } => Scope::RemoteContentHead,
                        RemoteAudioTarget::Relay { .. } => Scope::RelayHead,
                    },
                    cause: lianyin_share::structs::request::PlaybackSourceCause::SourceResolutionUnavailable,
                }
                .into());
            }
            #[cfg(not(feature = "local-preview"))]
            LoadSource::RemoteStream {
                client,
                target,
                resource,
                file_size,
                format_hint,
                acquisition,
                ..
            } => {
                let (range_scope, head_scope) = match target {
                    RemoteAudioTarget::Library { .. } => (Scope::RemoteContentRange, Scope::RemoteContentHead),
                    RemoteAudioTarget::Relay { .. } => (Scope::RelayRange, Scope::RelayHead),
                };
                let length = if let Some(length) = *file_size {
                    length
                } else {
                    let head = async {
                        match &*target {
                            RemoteAudioTarget::Library { music_id } => {
                                client.stream_music_head(music_id, resource).await
                            }
                            RemoteAudioTarget::Relay { relay_id, relay_token } => {
                                client.relay_music_head(relay_id, relay_token, resource).await
                            }
                        }
                    };
                    let observed = tokio::select! {
                        biased;
                        _ = lifetime.cancelled() => return Err(AudioSourceError::Join),
                        result = head => result.map_err(AudioSourceError::RemoteHead)?,
                    };
                    if let Some(hint) = observed.signature.and_then(super::direct::signature_hint) {
                        *format_hint = Some(hint.to_owned());
                    }
                    *resource = observed.resource;
                    *file_size = Some(observed.file_size);
                    observed.file_size
                };
                if length == 0 {
                    return Err(AudioSourceError::RemoteLengthZero(head_scope));
                }
                let range_target = match acquisition {
                    Some(download) => RangeTarget::SharedPlayback(download.clone()),
                    None => RangeTarget::Peer {
                        client: client.clone(),
                        target: target.clone(),
                    },
                };
                (Some((range_target, resource.clone(), length)), range_scope)
            }
            LoadSource::External { target, acquisition } => (
                Some((
                    match acquisition {
                        Some(download) => RangeTarget::SharedPlayback(download.clone()),
                        None => RangeTarget::External {
                            db: AppDb::get(),
                            target: target.clone(),
                        },
                    },
                    target.resource.clone(),
                    target.file_size,
                )),
                Scope::RemoteContentRange,
            ),
        };
        Ok(Self { source, range, scope })
    }

    pub(super) async fn with_media<T: Send + 'static>(
        &self,
        cancellation: &CancellationToken,
        tasks: &SourceWorkerTasks,
        keep_complete_copy: bool,
        read: impl FnOnce(OpenedMedia) -> Result<T, AudioSourceError> + Send + 'static,
    ) -> Result<T, AudioSourceError> {
        let remote = match &self.range {
            Some((target, version, size)) => {
                let (music_id, endpoint, format) = match &self.source {
                    LoadSource::RemoteStream {
                        current_music_id,
                        source_endpoint,
                        format_hint,
                        ..
                    } => (
                        current_music_id.clone(),
                        Some(source_endpoint.to_string()),
                        format_hint.clone(),
                    ),
                    LoadSource::External { target, .. } => (Some(target.music_id.clone()), None, None),
                    LoadSource::LocalFile { music_id, .. } => (music_id.clone(), None, None),
                    LoadSource::QueueAudio { .. } => {
                        unreachable!("queue audio has no file range")
                    }
                };
                let reader = HttpRangeReader::new_range_target(
                    AppDb::get(),
                    target.clone(),
                    music_id,
                    endpoint,
                    *size,
                    version.clone(),
                    format,
                    cancellation.clone(),
                    Some(tasks),
                    keep_complete_copy,
                )
                .await;
                match reader {
                    Ok(reader) => Some(reader),
                    Err(_) if cancellation.is_cancelled() => return Err(AudioSourceError::Join),
                    Err(error) => {
                        return Err(AudioSourceError::SourceFailure(read_failure(
                            &error,
                            Stage::Preparation,
                            self.scope,
                        )));
                    }
                }
            }
            None => None,
        };
        let mut pending = PendingRead(remote.as_ref().map(HttpRangeReader::cancel_handle));
        let reader_cancel = pending.0.clone();
        let scope = self.scope;
        let location = self.source.clone();
        let (ready, result) = tokio::sync::oneshot::channel();
        tasks.register(tokio::task::spawn_blocking(move || {
            let result = (|| {
                let source: Box<dyn MediaSource> = match remote {
                    Some(reader) => Box::new(reader),
                    None => Box::new(open_local_media(&location)?.ok_or(AudioSourceError::UnsupportedFormat)?),
                };
                read(OpenedMedia {
                    source,
                    reader_cancel,
                    scope,
                })
            })();
            let _ = ready.send(result);
        }));
        let result = tokio::select! {
            biased;
            _ = cancellation.cancelled() => return Err(AudioSourceError::Join),
            result = result => result.map_err(|_| AudioSourceError::Join)?,
        };
        pending.0.take();
        result
    }
}

struct PendingRead(Option<ReaderCancelHandle>);

impl Drop for PendingRead {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.cancel(DirectReadReaderCancelReason::Stop);
        }
    }
}

pub(super) fn open_local_media(source: &LoadSource) -> Result<Option<File>, AudioSourceError> {
    let LoadSource::LocalFile { path, resource, .. } = source else {
        return Ok(None);
    };
    open_local_file(Path::new(path), resource.as_ref())
        .map(Some)
        .map_err(|error| {
            AudioSourceError::SourceFailure(
                failure_from_error(&error)
                    .unwrap_or_else(|| io_failure(io::ErrorKind::Other, Stage::Preparation, Scope::LocalFileOpen)),
            )
        })
}

/// Symphonia uses EOF to signal both a short header and normal end of stream.
/// A failed Range read can carry a typed failure even with this I/O kind.
pub(super) fn is_plain_eof(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::UnexpectedEof && !error.get_ref().is_some_and(|inner| inner.is::<Failure>())
}

pub(super) fn read_failure(error: &io::Error, stage: Stage, scope: Scope) -> Failure {
    error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<Failure>())
        .copied()
        .unwrap_or_else(|| io_failure(error.kind(), stage, scope))
}
