//! One playback selection holds its authorization. Only matching versions share
//! bytes, never another execution's authority or decision to retain a file.

mod folder;
mod ranges;

use std::{
    collections::HashMap,
    ops::RangeInclusive,
    sync::{Arc, Weak},
};

use http::{HeaderMap, StatusCode, header};
use lianyin_share::structs::{
    music::MusicId,
    request::{PlaybackSourceCause as Cause, PlaybackSourceFailure, PlaybackSourceScope, PlaybackSourceStage},
    resource::{FileDerivation, RESOURCE_READ_HEADER, ResourceReadConstraint},
};
use parking_lot::Mutex;

use crate::{
    db::AppDb,
    music_player::{
        source_outcome::{external_failure_cause, failure_from_error},
        types::LoadSource,
    },
    resource_publication::{CacheWriter, DefaultPublicationNotifier},
};

use super::{RangeError, RangeStream, RangeTarget, RemoteAudioTarget, open_origin_range};
use ranges::Acquisition;

pub(crate) struct OpenedPlaybackRange {
    pub(crate) headers: HeaderMap,
    pub(crate) body: RangeStream,
}

#[derive(Clone, Default)]
pub(crate) struct PlaybackFiles(Arc<Mutex<HashMap<blake3::Hash, Weak<ranges::SharedFile>>>>);

enum Origin {
    Remote(RangeTarget),
    Folder(folder::Folder),
    /// A moved cache keeps its original handle. Never reopen the upstream.
    Retained,
}

/// Local catalog evidence can be stronger than the validator used on the
/// wire. In particular a mount timestamp is only useful for opening it here.
struct CatalogSource {
    music_id: MusicId,
    constraint: ResourceReadConstraint,
    peer: Option<(String, MusicId)>,
    format: Option<String>,
    derivation: FileDerivation,
}

/// Lifecycle is bounded by consumers. There is no background download job.
pub struct PlaybackFileDownload {
    origin: Origin,
    root: Option<String>,
    resource: ResourceReadConstraint,
    length: u64,
    file: Arc<Acquisition>,
    pub(in crate::music_player) version: Option<blake3::Hash>,
}

impl RangeTarget {
    /// File facts and bytes have the same scope. An active download already
    /// holds that version. A relay grant never becomes a cache key.
    pub(in crate::music_player) fn playback_version(
        &self,
        endpoint: Option<&str>,
        resource: &ResourceReadConstraint,
        length: u64,
    ) -> Option<blake3::Hash> {
        if !self.version_pinned(resource, length) {
            return None;
        }
        let scope = match self {
            Self::SharedPlayback(download) => return download.version,
            Self::Peer {
                target: RemoteAudioTarget::Library { music_id },
                ..
            } => serde_json::to_vec(&("peer", endpoint?, music_id, resource, length)),
            Self::External { target, .. } => serde_json::to_vec(&(
                "external",
                target.instance_id,
                target.revision,
                &target.version.etag,
                resource,
                length,
            )),
            _ => return None,
        };
        Some(blake3::hash(&scope.ok()?))
    }
}

impl PlaybackFileDownload {
    pub(in crate::music_player) async fn enable(db: &AppDb, source: &mut LoadSource) {
        if let LoadSource::LocalFile {
            path,
            resource: Some(identity),
            acquisition,
            ..
        } = source
        {
            if acquisition.is_none() && identity.origin.root.is_some() && !identity.origin.independent() {
                *acquisition = Self::folder(db.clone(), path, identity).await;
            }
            return;
        }
        let (origin, music_id, endpoint, resource, length, format, derivation, slot) = match source {
            LoadSource::RemoteStream {
                client,
                current_music_id: Some(music_id),
                source_endpoint,
                target: target @ RemoteAudioTarget::Library { .. },
                resource,
                file_size: Some(length),
                format_hint,
                derivation,
                acquisition,
            } => (
                RangeTarget::Peer {
                    client: client.clone(),
                    target: target.clone(),
                },
                music_id.clone(),
                Some(source_endpoint.as_str()),
                resource.clone(),
                *length,
                format_hint.clone(),
                *derivation,
                acquisition,
            ),
            LoadSource::External { target, acquisition } => (
                RangeTarget::External {
                    db: db.clone(),
                    target: target.clone(),
                },
                target.music_id.clone(),
                None,
                target.resource.clone(),
                target.file_size,
                None,
                FileDerivation::default(),
                acquisition,
            ),
            _ => return,
        };
        if slot.is_none() {
            *slot = Self::prepare(
                db.clone(),
                origin,
                music_id,
                endpoint,
                resource,
                length,
                format,
                derivation,
            )
            .await;
        }
    }

    pub(in crate::music_player) async fn prepare(
        db: AppDb,
        origin: RangeTarget,
        music_id: MusicId,
        endpoint: Option<&str>,
        resource: ResourceReadConstraint,
        length: u64,
        format: Option<String>,
        derivation: FileDerivation,
    ) -> Option<Arc<Self>> {
        if length == 0 {
            return None;
        }
        let mut constraint = resource.clone();
        let peer = match &origin {
            RangeTarget::Peer {
                target: RemoteAudioTarget::Library { music_id },
                ..
            } => Some((endpoint?.to_owned(), music_id.clone())),
            RangeTarget::External { target, .. } => {
                constraint.instance_id = Some(target.instance_id);
                None
            }
            _ => return None,
        };
        let version = origin.playback_version(endpoint, &resource, length);
        let source = CatalogSource {
            music_id,
            constraint,
            peer,
            format,
            derivation,
        };
        Self::acquire(db, Origin::Remote(origin), source, resource, length, version).await
    }

    /// Bind the actual provider before consulting its policy, even when
    /// another execution is already writing the same version.
    async fn acquire(
        db: AppDb,
        origin: Origin,
        source: CatalogSource,
        resource: ResourceReadConstraint,
        length: u64,
        version: Option<blake3::Hash>,
    ) -> Option<Arc<Self>> {
        let external = match &origin {
            Origin::Remote(RangeTarget::External { target, .. }) => Some(target.clone()),
            _ => None,
        };
        let CatalogSource {
            music_id,
            constraint,
            peer,
            format,
            derivation,
        } = source;
        let acquisition = tokio::task::spawn_blocking(move || {
            let (music_id, mut facts) = db
                .acquisition_source(&music_id, peer.as_ref().map(|(ep, id)| (ep.as_str(), id)), &constraint)
                .inspect_err(|error| tracing::warn!(%error, "cannot bind the selected source to the catalog"))
                .ok()?;
            let root = facts.origin_root.clone();
            db.complete_copy_sender().policy_for(root.as_deref())?;
            let file = Acquisition::open(&db, version, || {
                facts.derivation = derivation.merged(facts.derivation);
                let mut writer = CacheWriter::open(
                    db.clone(),
                    music_id,
                    format,
                    length,
                    constraint.content_key,
                    Arc::new(DefaultPublicationNotifier),
                    version,
                )?;
                writer.facts = facts;
                if let Some(external) = external {
                    writer.bind_external(external);
                }
                Some(writer)
            })?;
            Some((file, root))
        })
        .await
        .inspect_err(|error| tracing::warn!(%error, "audio file retention unavailable"))
        .ok()
        .flatten();
        let (file, root) = match acquisition {
            Some(pair) => pair,
            // A regular file can stay on the native, non-caching decoder path.
            None if matches!(origin, Origin::Folder(_)) => return None,
            // Keep this reader as passthrough so a later decoder or overlay
            // cannot enable retention for an already committed direct read.
            None => (Acquisition::new(None, Default::default()), None),
        };
        Some(Arc::new(Self {
            origin,
            resource,
            length,
            version,
            file,
            root,
        }))
    }

    pub(in crate::music_player) fn root(&self) -> Option<&str> {
        self.root.as_deref()
    }

    pub(in crate::music_player) fn is_folder(&self) -> bool {
        matches!(self.origin, Origin::Folder(_))
    }

    pub(in crate::music_player) fn retaining(&self) -> bool {
        self.file.retaining()
    }

    pub(in crate::music_player) fn stop_retaining(&self) {
        self.file.stop_retaining();
    }

    pub(in crate::music_player) fn presented(
        &self,
        lease: &Arc<()>,
        policy: &crate::resource_publication::RetentionPolicy,
    ) {
        self.file.shared.eligibility.presented(lease, policy);
    }

    pub(in crate::music_player) fn acquisition_id(&self) -> uuid::Uuid {
        self.file.shared.id
    }

    pub(in crate::music_player) fn retained_cache(
        opened: &crate::resource_reader::LocalResourceReadIdentity,
        file: std::fs::File,
        length: u64,
    ) -> Option<Arc<Self>> {
        if opened.origin.retention != Some(lianyin_share::structs::resource::ResourceRetention::Cache) {
            return None;
        }
        Some(Arc::new(Self {
            origin: Origin::Retained,
            root: opened.origin.root.clone(),
            resource: opened.constraint(),
            length,
            file: Acquisition::new(Some(file), Default::default()),
            version: None,
        }))
    }

    pub(crate) fn resource(&self) -> &ResourceReadConstraint {
        &self.resource
    }
    pub(crate) fn length(&self) -> u64 {
        self.length
    }
    pub(in crate::music_player) fn reusable(&self) -> bool {
        matches!(self.origin, Origin::Retained) || self.version.is_some()
    }
    pub(in crate::music_player) fn available(&self) -> bool {
        match &self.origin {
            Origin::Remote(RangeTarget::External { db, target }) => db
                .external_resource_qualifies(&target.music_id, target.instance_id, &self.resource)
                .unwrap_or(false),
            _ => true,
        }
    }

    pub(crate) async fn open(
        self: &Arc<Self>,
        bytes: RangeInclusive<u64>,
    ) -> Result<OpenedPlaybackRange, PlaybackSourceFailure> {
        let (start, end) = bytes.into_inner();
        if start > end || end >= self.length || !self.available() {
            return Err(failure(Cause::SourceResolutionUnavailable));
        }
        let mut headers = HeaderMap::new();
        headers.insert(header::CONTENT_LENGTH, (end - start + 1).into());
        headers.insert(
            header::CONTENT_RANGE,
            format!("bytes {start}-{end}/{}", self.length).parse().unwrap(),
        );
        headers.insert(header::ACCEPT_RANGES, http::HeaderValue::from_static("bytes"));
        headers.insert(
            RESOURCE_READ_HEADER,
            serde_json::to_string(&self.resource)
                .ok()
                .and_then(|s| s.parse().ok())
                .ok_or_else(|| failure(Cause::SourceResolutionUnavailable))?,
        );

        let body = if self.reusable() {
            self.file
                .read(self.clone(), start..end + 1, ranges::Demand::Playback)
                .await?
        } else {
            self.unpinned_stream(start, end).await.map_err(failure)?
        };
        Ok(OpenedPlaybackRange { headers, body })
    }

    /// Fill only decoder skips, at lower priority than the active request.
    pub(in crate::music_player) async fn fill_skipped(
        self: &Arc<Self>,
        gap: std::ops::Range<u64>,
        idle: std::time::Duration,
    ) {
        if !self.retaining() || !self.reusable() || !self.available() {
            return;
        }
        let fetch = self.file.read(self.clone(), gap, ranges::Demand::ReadAhead);
        if let Err(cause) = drain_skipped(fetch, idle).await {
            tracing::debug!(?cause, "decoder read-ahead interrupted");
        }
    }

    async fn unpinned_stream(self: &Arc<Self>, start: u64, end: u64) -> Result<RangeStream, Cause> {
        use futures_util::StreamExt;
        use lianyin_share::structs::request::PlaybackSourceIo;
        let window = crate::music_player::http_range_reader::SEGMENT_SIZE as u64;
        match self.upstream(start..=end).await {
            Ok(stream) => {
                if start == 0 && end + 1 == self.length {
                    return Ok(self.file.single_response(stream, self.length));
                }
                return Ok(stream);
            }
            Err(Cause::HttpStatus(413 | 416) | Cause::Io(PlaybackSourceIo::Unsupported)) if end - start >= window => {}
            Err(error) => return Err(error),
        }

        // A server may only serve bounded ranges. Keep validating each one
        // and feed the decoder directly, never register their concatenation.
        let source = self.clone();
        let mut to = start + window - 1;
        let mut current = self.upstream(start..=to).await?;
        Ok(Box::pin(async_stream::try_stream! {
            let mut offset = start;
            loop {
                while let Some(bytes) = current.next().await {
                    let bytes = bytes?;
                    offset += bytes.len() as u64;
                    if offset > to + 1 { Err(range_error(Cause::Transport))?; }
                    yield bytes;
                }
                if offset != to + 1 { Err(range_error(Cause::Transport))?; }
                if to == end { break; }
                to = end.min(offset.saturating_add(window - 1));
                current = source.upstream(offset..=to).await.map_err(range_error)?;
            }
        }))
    }

    async fn upstream(&self, bytes: RangeInclusive<u64>) -> Result<RangeStream, Cause> {
        let remote = match &self.origin {
            Origin::Folder(folder) => return folder.open(bytes).await,
            Origin::Remote(remote) => remote,
            Origin::Retained => return Err(Cause::SourceResolutionUnavailable),
        };
        let expected = format!("bytes {}-{}/{}", bytes.start(), bytes.end(), self.length);
        let extent = bytes.end() - bytes.start() + 1;
        let mut accepted = false;
        let (stream, _) = open_origin_range(
            remote,
            &self.resource,
            bytes,
            &crate::audio_transfer::new_id(),
            |_| true,
            |status, headers| {
                accepted = status == StatusCode::PARTIAL_CONTENT
                    && headers
                        .get(header::CONTENT_LENGTH)
                        .is_none_or(|value| value.to_str().ok().and_then(|s| s.parse::<u64>().ok()) == Some(extent))
                    && headers
                        .get(header::CONTENT_RANGE)
                        .is_some_and(|value| value == expected.as_str());
            },
        )
        .await
        .map_err(|error| {
            failure_from_error(&error)
                .map(|failure| failure.cause)
                .or_else(|| {
                    matches!(
                        error.downcast_ref::<crate::external_source::ExternalSourceError>(),
                        Some(crate::external_source::ExternalSourceError::UnsupportedRange)
                    )
                    .then_some(Cause::Io(
                        lianyin_share::structs::request::PlaybackSourceIo::Unsupported,
                    ))
                })
                .or_else(|| external_failure_cause(&error))
                .unwrap_or(Cause::Transport)
        })?;
        if !accepted {
            return Err(Cause::SourceResolutionUnavailable);
        }
        // Count at the validated origin boundary, including direct and bounded
        // responses that deliberately bypass the writer.
        use futures_util::TryStreamExt;
        let shared = self.file.shared.clone();
        Ok(Box::pin(stream.inspect_ok(move |bytes| {
            shared
                .received
                .fetch_add(bytes.len() as u64, std::sync::atomic::Ordering::Relaxed);
        })))
    }
}

fn failure(cause: Cause) -> PlaybackSourceFailure {
    PlaybackSourceFailure {
        stage: PlaybackSourceStage::Read,
        scope: PlaybackSourceScope::RemoteContentRange,
        cause,
    }
}

fn range_error(cause: Cause) -> RangeError {
    RangeError {
        cancelled: false,
        cause,
    }
}

async fn drain_skipped(
    fetch: impl Future<Output = Result<RangeStream, PlaybackSourceFailure>>,
    idle: std::time::Duration,
) -> Result<(), Cause> {
    use futures_util::StreamExt;
    use tokio::time::timeout;
    // A large tag can take longer than one idle interval. Only a stalled
    // open or read is terminal; the caller owns seek and stop cancellation.
    let mut body = timeout(idle, fetch)
        .await
        .map_err(|_| Cause::TransportTimeout)?
        .map_err(|error| error.cause)?;
    while let Some(chunk) = timeout(idle, body.next()).await.map_err(|_| Cause::TransportTimeout)? {
        chunk.map_err(|error| error.cause)?;
    }
    Ok(())
}

#[cfg(test)]
#[tokio::test(start_paused = true)]
async fn cache_range_decoder_gap_timeout_counts_only_idle_time() {
    use std::time::Duration;
    let body: RangeStream = Box::pin(async_stream::try_stream! {
        for _ in 0..3 {
            tokio::time::sleep(Duration::from_secs(6)).await;
            yield bytes::Bytes::from_static(b"tag");
        }
    });
    let idle = Duration::from_secs(10);
    assert_eq!(drain_skipped(std::future::ready(Ok(body)), idle).await, Ok(()));
    let stalled: RangeStream = Box::pin(futures_util::stream::pending());
    assert_eq!(
        drain_skipped(std::future::ready(Ok(stalled)), idle).await,
        Err(Cause::TransportTimeout)
    );
}
