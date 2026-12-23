//! Per-preparation source cursor. Zone retains it through real decoder/device results.
mod known;
#[cfg(not(feature = "local-preview"))]
mod peer;
mod ranking;
use super::{Zone, ZoneState};
use crate::{
    db::AppDb,
    music_player::{
        source_outcome::{external_failure_cause, failure_from_error},
        types::{LoadSource, PreciseCommitError},
    },
};
use lianyin_share::structs::player_state::ZoneSourcePreference;
use lianyin_share::structs::{
    music::{Music, MusicId},
    request::{PlaybackSourceCause, PlaybackSourceFailure, PlaybackSourceScope, PlaybackSourceStage},
    resource::{FileContentKey, ResourceLocator, ResourceReadCandidate, ResourceReadConstraint},
    zone_control::{ZoneQueueEntrySources, ZoneQueueSourceReference, ZoneSelectedFile},
};
use ranking::{Candidate, Location, Quality, take_next};
use std::{collections::HashSet, sync::Arc};
use tokio_util::sync::CancellationToken;

pub(super) use crate::music_player::selection::SOURCE_PREPARATION_TIMEOUT;

const NETWORK_CANDIDATE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct SourceInput {
    /// Local read scope can differ from the newly localized Queue catalog ID.
    read_music_id: Option<MusicId>,
    locator: ResourceLocator,
    resource: ResourceReadConstraint,
    external_revision: Option<u64>,
}

impl From<ResourceReadCandidate> for SourceInput {
    fn from(candidate: ResourceReadCandidate) -> Self {
        let instance_id = match &candidate.locator {
            ResourceLocator::External { instance_id, .. } => Some(*instance_id),
            _ => candidate.observation.map(|observation| observation.instance_id),
        };
        Self {
            read_music_id: None,
            locator: candidate.locator,
            resource: ResourceReadConstraint {
                version: candidate
                    .external_revision
                    .map(|revision| lianyin_share::structs::resource::ResourceReadVersion::External { revision }),
                content_key: candidate.required_content_key.or(candidate.content_key),
                instance_id,
            },
            external_revision: candidate.external_revision,
        }
    }
}

/// Each preparation owns one total deadline, its known set and any outstanding lookups.
pub(super) struct SourceCandidates {
    db: AppDb,
    music_id: MusicId,
    endpoint: Option<Arc<crate::endpoint_server::EndpointServer>>,
    saved: Vec<Candidate>,
    preference: ZoneSourcePreference,
    #[cfg(not(feature = "local-preview"))]
    peer: peer::PeerSearch,
    pub(super) deadline: tokio::time::Instant,
    pub(super) cancellation: CancellationToken,
    last_error: PreciseCommitError,
    queue_audio: Option<lianyin_share::structs::audio_input::QueueAudioSource>,
}

impl SourceCandidates {
    pub(super) fn new(
        endpoint: Option<Arc<crate::endpoint_server::EndpointServer>>,
        music_id: MusicId,
        music: &Music,
        cancellation: CancellationToken,
        preference: ZoneSourcePreference,
        queue_candidate: Option<&super::queue_deletion::QueueCandidateIdentity>,
    ) -> Result<Self, PreciseCommitError> {
        let db = crate::db::AppDb::get();
        let batch = known::load(&db, music_id.clone(), music, queue_candidate)?;
        Ok(Self {
            db,
            music_id,
            endpoint,
            preference,
            saved: batch.saved,
            #[cfg(not(feature = "local-preview"))]
            peer: batch.peer,
            deadline: tokio::time::Instant::now() + SOURCE_PREPARATION_TIMEOUT,
            cancellation,
            last_error: Zone::source_resolution_unavailable(),
            queue_audio: batch.queue_audio,
        })
    }

    pub(super) fn failed(&mut self, error: PreciseCommitError) {
        if !matches!(
            error,
            PreciseCommitError::SourceFailure(PlaybackSourceFailure {
                cause: PlaybackSourceCause::SourceResolutionUnavailable,
                ..
            })
        ) || matches!(
            self.last_error,
            PreciseCommitError::SourceFailure(PlaybackSourceFailure {
                cause: PlaybackSourceCause::SourceResolutionUnavailable,
                ..
            })
        ) {
            self.last_error = error;
        }
    }

    pub(super) async fn next(&mut self) -> Result<LoadSource, PreciseCommitError> {
        let cancel = self.cancellation.clone();
        let deadline = self.deadline;
        let db = self.db.clone();
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(PreciseCommitError::StaleExecution),
            result = tokio::time::timeout_at(deadline, self.next_inner(&db)) => result.unwrap_or_else(|_| {
                Err(Zone::source_resolution_error(PlaybackSourceCause::TransportTimeout))
            }),
        }
    }

    async fn next_inner(&mut self, db: &AppDb) -> Result<LoadSource, PreciseCommitError> {
        if let Some(source) = self.queue_audio.take() {
            use lianyin_share::structs::audio_input::{AudioSourceLocation, QueueAudioSource};
            if let QueueAudioSource::Saved {
                owner,
                id,
                kind: lianyin_share::structs::audio_input::AudioSourceKind::File,
            } = &source
                && let Some(AudioSourceLocation::File { path }) =
                    crate::music_player::audio_input::queue::local_location(*owner, *id)
                        .map_err(|_| Zone::source_resolution_unavailable())?
            {
                return Ok(LoadSource::LocalFile {
                    path,
                    music_id: Some(self.music_id.clone()),
                    acquisition: None,
                    resource: None,
                });
            }
            return Ok(LoadSource::QueueAudio {
                music_id: self.music_id.clone(),
                endpoint: self.endpoint.clone(),
                source,
            });
        }
        loop {
            let Some(path) = take_next(&mut self.saved, self.preference) else {
                #[cfg(not(feature = "local-preview"))]
                {
                    self.discover(db).await?;
                    continue;
                }
                #[cfg(feature = "local-preview")]
                return Err(self.last_error.clone());
            };
            let candidate = path.input;
            let resource = candidate.resource;
            let read_music_id = candidate.read_music_id.as_ref().unwrap_or(&self.music_id);
            let result = match candidate.locator {
                ResourceLocator::External { instance_id, .. } => tokio::time::timeout(
                    NETWORK_CANDIDATE_TIMEOUT,
                    crate::external_source::http::ExternalReadTarget::open(
                        db,
                        read_music_id.clone(),
                        instance_id,
                        resource,
                        candidate.external_revision,
                    ),
                )
                .await
                .map_err(|_| Zone::source_resolution_error(PlaybackSourceCause::TransportTimeout))
                .and_then(|result| {
                    result
                        .map(|target| LoadSource::External {
                            target,
                            acquisition: None,
                        })
                        .map_err(|error| {
                            external_failure_cause(&error)
                                .map(Zone::source_resolution_error)
                                .unwrap_or_else(Zone::source_resolution_unavailable)
                        })
                }),
                ResourceLocator::LocalFile { .. } => {
                    let open = crate::music_player::local_resource::resolve_local_source(
                        db.clone(),
                        read_music_id.clone(),
                        resource,
                    );
                    let opened = if path.location == Location::HostExternal {
                        match tokio::time::timeout(NETWORK_CANDIDATE_TIMEOUT, open).await {
                            Ok(result) => result,
                            Err(_) => {
                                self.failed(Zone::source_resolution_error(PlaybackSourceCause::TransportTimeout));
                                continue;
                            }
                        }
                    } else {
                        open.await
                    };
                    match opened {
                        Ok(Some(source)) => Ok(source),
                        Ok(None) => Err(Zone::source_resolution_unavailable()),
                        Err(error) => Err(failure_from_error(&error)
                            .map(PreciseCommitError::SourceFailure)
                            .unwrap_or_else(Zone::source_resolution_unavailable)),
                    }
                }
                #[cfg(feature = "local-preview")]
                ResourceLocator::PeerMusic { .. } => continue,
                #[cfg(not(feature = "local-preview"))]
                ResourceLocator::PeerMusic { endpoint_id, music_id } => {
                    self.remote(endpoint_id, music_id, resource, read_music_id.clone(), path.discovered)
                        .await
                }
            };
            match result {
                Ok(mut source) => {
                    // Bind once, only for a newly selected host source. Seeking
                    // and rebuilding an output reuse even a direct-read choice.
                    crate::music_player::file_range::PlaybackFileDownload::enable(db, &mut source).await;
                    return Ok(source);
                }
                Err(error) => self.failed(error),
            }
        }
    }
}

impl Zone {
    pub(super) fn source_resolution_error(cause: PlaybackSourceCause) -> PreciseCommitError {
        PreciseCommitError::SourceFailure(PlaybackSourceFailure {
            stage: PlaybackSourceStage::Preparation,
            scope: PlaybackSourceScope::ControllerSourceResolution,
            cause,
        })
    }
    pub(super) fn source_resolution_unavailable() -> PreciseCommitError {
        Self::source_resolution_error(PlaybackSourceCause::SourceResolutionUnavailable)
    }
    pub(super) fn lookup_source_music(
        music_id: &MusicId,
        candidate: Option<&super::queue_deletion::QueueCandidateIdentity>,
    ) -> Result<Music, PreciseCommitError> {
        crate::db::AppDb::get()
            .playback_music(music_id, candidate.map(|c| &c.cursor), None, None)
            .map_err(|_| PreciseCommitError::SourcePreparationUnavailable)?
            .ok_or_else(Self::source_resolution_unavailable)
    }
    pub(super) async fn resolve_load_source(
        state: &ZoneState,
        requested_music_id: &MusicId,
        music: &Music,
    ) -> Result<LoadSource, PreciseCommitError> {
        let queue_candidate = Self::current_queue_candidate(state);
        Self::resolve_load_source_with_endpoint(
            state.endpoint_server.as_ref(),
            requested_music_id,
            music,
            state.source_preference,
            queue_candidate.as_ref(),
        )
        .await
    }
    pub(super) async fn resolve_load_source_with_endpoint(
        endpoint: Option<&Arc<crate::endpoint_server::EndpointServer>>,
        music_id: &MusicId,
        music: &Music,
        preference: ZoneSourcePreference,
        queue_candidate: Option<&super::queue_deletion::QueueCandidateIdentity>,
    ) -> Result<LoadSource, PreciseCommitError> {
        SourceCandidates::new(
            endpoint.cloned(),
            music_id.clone(),
            music,
            CancellationToken::new(),
            preference,
            queue_candidate,
        )?
        .next()
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(feature = "local-preview"))]
    include!("private_tests/source_resolution.rs");

    // T2: the cursor must move past a live HTTP request that never returns.
    #[tokio::test]
    async fn stalled_external_probe_leaves_time_for_the_next_candidate() {
        use crate::{db::ExternalResource, external_source::tests::ProtocolFixture};
        use lianyin_share::structs::external_source::ExternalSourceKind;

        let directory = tempfile::tempdir().unwrap();
        let db = AppDb::new_for_test(directory.path()).unwrap();
        let stalled = ProtocolFixture::new(ExternalSourceKind::WebDav).await;
        let available = ProtocolFixture::new(ExternalSourceKind::Navidrome).await;
        let first = stalled.admit(&db, "stalled").await;
        let second = available.admit(&db, "available").await;
        let music_id = first.music_id.clone();
        let available_instance = second.instance_id;
        let input = |resource: ExternalResource| SourceInput {
            read_music_id: Some(resource.music_id),
            locator: ResourceLocator::External {
                library_id: resource.root_id,
                instance_id: resource.instance_id,
            },
            resource: ResourceReadConstraint {
                instance_id: Some(resource.instance_id),
                ..Default::default()
            },
            external_revision: Some(resource.revision),
        };
        let mut candidates = SourceCandidates {
            queue_audio: None,
            db,
            music_id,
            endpoint: None,
            preference: Default::default(),
            saved: [input(first), input(second)]
                .into_iter()
                .enumerate()
                .map(|(index, input)| Candidate {
                    #[cfg(not(feature = "local-preview"))]
                    discovered: None,
                    input,
                    location: Location::HostExternal,
                    quality: Quality::default(),
                    original: index == 0,
                })
                .collect(),
            #[cfg(not(feature = "local-preview"))]
            peer: Default::default(),
            deadline: tokio::time::Instant::now() + SOURCE_PREPARATION_TIMEOUT,
            cancellation: CancellationToken::new(),
            last_error: Zone::source_resolution_unavailable(),
        };

        stalled.block_version_probe();
        let candidate = tokio::time::timeout(std::time::Duration::from_secs(9), candidates.next())
            .await
            .expect("a stalled probe must not consume the time needed by the next candidate")
            .expect("the remaining candidate is playable");
        assert!(matches!(
            candidate,
            LoadSource::External { target, .. } if target.instance_id == available_instance
        ));
        assert!(matches!(
            candidates.last_error,
            PreciseCommitError::SourceFailure(PlaybackSourceFailure {
                stage: PlaybackSourceStage::Preparation,
                cause: PlaybackSourceCause::TransportTimeout,
                ..
            })
        ));
    }
}
