//! Authorized byte access for finite media. Caching and decoder scheduling are caller-owned.

use std::{
    fmt::{Display, Formatter, Result as FmtResult},
    ops::RangeInclusive,
    pin::Pin,
    sync::Arc,
};

use futures_util::{Stream, StreamExt};
use lianyin_share::structs::{
    request::{PlaybackSourceCause, PlaybackSourceFailure, PlaybackSourceScope, PlaybackSourceStage},
    resource::ResourceReadConstraint,
};

use crate::{
    db::AppDb,
    endpoint_server::CommittedPeerProductClient,
    external_source::http::{ExternalReadTarget, ExternalSourceRead},
};

use super::types::RemoteAudioTarget;

#[cfg(not(feature = "local-preview"))]
mod peer;
mod playback_download;
pub(crate) use playback_download::{PlaybackFileDownload, PlaybackFiles};

#[derive(Clone)]
pub(super) enum RangeCancel {
    #[cfg(not(feature = "local-preview"))]
    Peer(iroh_h3_client::RequestCancelHandle),
    External(tokio_util::sync::CancellationToken),
}
impl RangeCancel {
    pub(super) fn cancel(&self) {
        match self {
            #[cfg(not(feature = "local-preview"))]
            Self::Peer(c) => c.cancel(),
            Self::External(c) => c.cancel(),
        }
    }
}
#[derive(Clone)]
pub(super) enum RangeTarget {
    Peer {
        client: Arc<CommittedPeerProductClient>,
        target: RemoteAudioTarget,
    },
    SharedPlayback(Arc<PlaybackFileDownload>),
    External {
        db: AppDb,
        target: ExternalReadTarget,
    },
    ExternalDiscovery {
        db: AppDb,
        target: ExternalSourceRead,
    },
}
impl RangeTarget {
    pub(super) fn version_pinned(&self, resource: &ResourceReadConstraint, length: u64) -> bool {
        match self {
            Self::Peer { .. } => resource.pins_file_bytes(length),
            Self::External { target, .. } => target.pins_file_bytes(resource),
            Self::SharedPlayback(download) => {
                download.resource() == resource && download.length() == length && download.reusable()
            }
            Self::ExternalDiscovery { .. } => false,
        }
    }

    pub(super) fn scope(&self) -> PlaybackSourceScope {
        match self {
            Self::Peer {
                target: RemoteAudioTarget::Relay { .. },
                ..
            } => PlaybackSourceScope::RelayRange,
            _ => PlaybackSourceScope::RemoteContentRange,
        }
    }
}

#[derive(Debug)]
pub(crate) struct RangeError {
    pub(crate) cancelled: bool,
    pub(crate) cause: PlaybackSourceCause,
}
impl Display for RangeError {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        f.write_str("audio range transport failed")
    }
}
impl std::error::Error for RangeError {}

pub(crate) type RangeStream = Pin<Box<dyn Stream<Item = Result<bytes::Bytes, RangeError>> + Send>>;

/// Use the same scoped request and validated resource for every finite audio consumer.
pub(super) async fn open_range(
    target: &RangeTarget,
    resource: &ResourceReadConstraint,
    bytes: RangeInclusive<u64>,
    request_id: &str,
    register: impl FnOnce(RangeCancel) -> bool,
    headers: impl FnOnce(http::StatusCode, &http::HeaderMap),
) -> anyhow::Result<(RangeStream, RangeCancel)> {
    if let RangeTarget::SharedPlayback(download) = target {
        let token = tokio_util::sync::CancellationToken::new();
        let cancel = RangeCancel::External(token.clone());
        anyhow::ensure!(register(cancel.clone()), "range superseded");
        let opened = tokio::select! {
            biased;
            _ = token.cancelled() => anyhow::bail!("range cancelled"),
            result = download.open(bytes) => result?,
        };
        headers(http::StatusCode::PARTIAL_CONTENT, &opened.headers);
        return Ok((Box::pin(opened.body.take_until(token.cancelled_owned())), cancel));
    }
    open_origin_range(target, resource, bytes, request_id, register, headers).await
}

async fn open_origin_range(
    target: &RangeTarget,
    resource: &ResourceReadConstraint,
    bytes: RangeInclusive<u64>,
    request_id: &str,
    register: impl FnOnce(RangeCancel) -> bool,
    headers: impl FnOnce(http::StatusCode, &http::HeaderMap),
) -> anyhow::Result<(RangeStream, RangeCancel)> {
    let (start, end) = bytes.into_inner();
    match target {
        #[cfg(feature = "local-preview")]
        RangeTarget::Peer { .. } => {
            let _ = (resource, request_id);
            anyhow::bail!(PlaybackSourceFailure {
                stage: PlaybackSourceStage::Read,
                scope: target.scope(),
                cause: PlaybackSourceCause::SourceResolutionUnavailable,
            })
        }
        #[cfg(not(feature = "local-preview"))]
        RangeTarget::Peer { client, target } => {
            peer::open_peer_range(client, target, resource, start..=end, request_id, register, headers).await
        }
        RangeTarget::SharedPlayback(_) => unreachable!("playback opens its selected origin"),
        RangeTarget::External { db, target } => external_range(target.range(db, start, end), register, headers).await,
        RangeTarget::ExternalDiscovery { db, target } => {
            external_range(target.range(db, start, end), register, headers).await
        }
    }
}

async fn external_range(
    request: impl std::future::Future<Output = anyhow::Result<reqwest::Response>>,
    register: impl FnOnce(RangeCancel) -> bool,
    headers: impl FnOnce(http::StatusCode, &http::HeaderMap),
) -> anyhow::Result<(RangeStream, RangeCancel)> {
    let token = tokio_util::sync::CancellationToken::new();
    let cancel = RangeCancel::External(token.clone());
    anyhow::ensure!(register(cancel.clone()), "range superseded");
    let response = tokio::select! { _=token.cancelled()=>anyhow::bail!("range cancelled"),result=request=>result? };
    headers(response.status(), response.headers());
    let stream = response.bytes_stream().map(|r| {
        r.map_err(|error| RangeError {
            cancelled: false,
            cause: if error.is_timeout() {
                PlaybackSourceCause::TransportTimeout
            } else {
                PlaybackSourceCause::Transport
            },
        })
    });
    let stream = stream.take_until(token.clone().cancelled_owned());
    Ok((Box::pin(stream), cancel))
}

#[test]
fn cache_range_equal_length_without_time_does_not_pin_peer_bytes() {
    use lianyin_share::structs::resource::{ResourceFileVersion, ResourceInstanceId, ResourceReadVersion};
    let mut resource = ResourceReadConstraint {
        instance_id: Some(ResourceInstanceId::new()),
        version: Some(ResourceReadVersion::LocalFile(ResourceFileVersion {
            size: 8,
            modified_ns: None,
        })),
        content_key: None,
    };
    assert!(!resource.pins_file_bytes(8));
    resource.version = Some(ResourceReadVersion::LocalFile(ResourceFileVersion {
        size: 8,
        modified_ns: Some(123),
    }));
    assert!(resource.pins_file_bytes(8));
    assert!(!resource.pins_file_bytes(9));
}

#[cfg(test)]
#[tokio::test]
async fn cache_range_shared_gap_survives_first_reader() {
    use crate::external_source::tests::ProtocolFixture;
    use lianyin_share::structs::external_source::ExternalSourceKind;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    let fixture = ProtocolFixture::with_frames(ExternalSourceKind::WebDav, 600_000).await;
    let dir = tempfile::tempdir().unwrap();
    let db = AppDb::new_for_test(dir.path()).unwrap();
    let resource = fixture.admit(&db, "ranges").await;
    let target = ExternalReadTarget::open(&db, resource.music_id, resource.instance_id, Default::default(), None)
        .await
        .unwrap();
    let acquire = || {
        PlaybackFileDownload::prepare(
            db.clone(),
            RangeTarget::External {
                db: db.clone(),
                target: target.clone(),
            },
            target.music_id.clone(),
            None,
            target.resource.clone(),
            target.file_size,
            None,
            Default::default(),
        )
    };
    // Delay the pending checkpoint while immediately opening the same file.
    let mut owner = crate::resource_publication::PublicationWork::new(&db);
    let first = acquire().await.unwrap();
    let other = acquire().await.unwrap();
    fixture.ranges.lock().unwrap().clear();
    let blocked = &fixture.blocked_range;
    blocked.enabled.store(true, Ordering::SeqCst);
    let mut reader = first.open(10..=99).await.unwrap().body;
    assert_eq!(reader.next().await.unwrap().unwrap(), &fixture.bytes[10..22]);
    tokio::time::timeout(Duration::from_secs(3), blocked.blocked.notified())
        .await
        .unwrap();
    let mut survivor = other.open(40..=119).await.unwrap().body;
    // The first listener withdrew its own retention. The second still
    // owns the pending gap and must be able to reopen it without a fetch.
    first.stop_retaining();
    assert!(!first.retaining() && other.retaining());
    blocked.enabled.store(false, Ordering::SeqCst);
    blocked.release.notify_one();
    // The direct reader keeps playing and then pauses with its stream alive.
    // It must not take bytes that are still needed by the other reader.
    assert_eq!(reader.next().await.unwrap().unwrap(), &fixture.bytes[22..100]);
    let actual = tokio::time::timeout(Duration::from_secs(3), async {
        let mut actual = Vec::new();
        while let Some(bytes) = survivor.next().await {
            actual.extend_from_slice(&bytes.unwrap());
        }
        actual
    })
    .await
    .expect("remaining reader stalled");
    assert_eq!(actual, fixture.bytes[40..120]);
    drop(reader);
    drop(first);
    drop(survivor);
    drop(other);
    let reopened = acquire().await.unwrap();
    let mut reread = reopened.open(40..=119).await.unwrap().body;
    let mut bytes = Vec::new();
    while let Some(chunk) = reread.next().await {
        bytes.extend_from_slice(&chunk.unwrap());
    }
    owner.shutdown().await;
    assert_eq!(bytes, actual);
    assert_eq!(
        fixture
            .ranges
            .lock()
            .unwrap()
            .iter()
            .map(|(_, a, b)| (*a, *b))
            .collect::<Vec<_>>(),
        [(10, 99), (100, 119)]
    );
}

#[cfg(test)]
#[tokio::test]
async fn cache_range_unpinned_stream_stays_whole() {
    use crate::external_source::tests::ProtocolFixture;
    use crate::music_player::http_range_reader::{HttpRangeReader, SourceWorkerTasks};
    use lianyin_share::structs::external_source::ExternalSourceKind;
    use std::io::{Read, Seek, SeekFrom};

    let fixture = ProtocolFixture::with_frames(ExternalSourceKind::WebDav, 600_000).await;
    let dir = tempfile::tempdir().unwrap();
    let db = AppDb::new_for_test(dir.path()).unwrap();
    fixture.omit_etag.store(true, std::sync::atomic::Ordering::SeqCst);
    let resource = fixture.admit(&db, "unversioned").await;
    let target = ExternalReadTarget::open(&db, resource.music_id, resource.instance_id, Default::default(), None)
        .await
        .unwrap();
    assert!(target.version.etag.is_none() && target.resource.content_key.is_none());
    fixture.ranges.lock().unwrap().clear();
    let tasks = SourceWorkerTasks::default();
    let mut reader = HttpRangeReader::new_external(db.clone(), target.clone(), Default::default(), Some(&tasks), true)
        .await
        .unwrap();
    let version = fixture.version.clone();
    let original_tail = fixture.bytes[fixture.bytes.len() - 16..].to_vec();
    let bytes = tokio::task::spawn_blocking(move || -> std::io::Result<_> {
        reader.seek(SeekFrom::End(-16))?;
        let mut probe = [0; 16];
        reader.read_exact(&mut probe)?;
        assert_eq!(probe.as_slice(), original_tail.as_slice());
        version.store(2, std::sync::atomic::Ordering::SeqCst);
        reader.seek(SeekFrom::Start(0))?;
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes)?;
        Ok(bytes)
    })
    .await
    .unwrap()
    .unwrap();
    tasks.join(false).await;
    let mut replacement = fixture.bytes.clone();
    *replacement.last_mut().unwrap() ^= 0x40;
    assert!(
        bytes == replacement,
        "the probe must not be stitched into the new response"
    );
    let intervals = fixture.ranges.lock().unwrap().clone();
    assert_eq!(intervals.len(), 3, "{intervals:?}");
    let last = bytes.len() - 1;
    assert_eq!((intervals[0].1, intervals[0].2), (0, last));
    assert!(intervals[1].1 > 0 && intervals[1].1 <= last - 15);
    assert_eq!(intervals[1].2, last);
    assert_eq!((intervals[2].1, intervals[2].2), (0, last));

    fixture.limit_ranges.store(true, std::sync::atomic::Ordering::SeqCst);
    let mut owner = crate::resource_publication::PublicationWork::new(&db);
    let mut reader = HttpRangeReader::new_external(db.clone(), target.clone(), Default::default(), Some(&tasks), true)
        .await
        .expect("a source rejecting a large Range can still stream in bounded reads");
    let bytes = tokio::task::spawn_blocking(move || -> std::io::Result<_> {
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes)?;
        Ok(bytes)
    })
    .await
    .unwrap()
    .unwrap();
    tasks.join(true).await;
    owner.shutdown().await;
    assert!(bytes == replacement);
    assert!(fixture.ranges.lock().unwrap().len() >= intervals.len() + 2);
    assert!(
        db.resolve_music_resources(&target.music_id)
            .unwrap()
            .iter()
            .all(|c| !matches!(
                c.locator,
                lianyin_share::structs::resource::ResourceLocator::LocalFile { .. }
            ))
    );
}
