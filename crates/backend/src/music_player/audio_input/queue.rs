//! Queue references reuse the published input or network input on every open.
use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use lianyin_share::{
    EndpointId,
    structs::{
        audio_input::{AudioSourceKind, AudioSourceLocation, LOCAL_CAPTURE_SOURCE_ID, QueueAudioSource},
        music::MusicId,
        request::PlaybackSourceOutcome,
    },
};
use tokio_util::sync::CancellationToken;
use url::Url;
use uuid::Uuid;

#[cfg(not(feature = "local-preview"))]
use super::shared;
use super::{buffered::BufferedInput, decode::AudioSourceError};
use crate::{
    db::AppDb,
    endpoint_server::EndpointServer,
    music_player::{http_range_reader::SourceWorkerTasks, types::ZoneInputSource},
};

pub(crate) fn network_address(address: &str) -> Result<Url> {
    let mut url = Url::parse(address.trim()).context("Enter an HTTP or HTTPS audio address.")?;
    ensure!(
        matches!(url.scheme(), "http" | "https") && url.has_host(),
        "Enter an HTTP or HTTPS audio address."
    );
    url.set_fragment(None);
    Ok(url)
}

pub(crate) fn valid_source(source: &QueueAudioSource) -> bool {
    match source {
        QueueAudioSource::Saved { id, kind, .. } => {
            *id != LOCAL_CAPTURE_SOURCE_ID && matches!(kind, AudioSourceKind::File | AudioSourceKind::Network)
        }
        QueueAudioSource::Link { url } => network_address(url).is_ok_and(|parsed| parsed.as_str() == url),
    }
}

pub(crate) fn music_id(source: &QueueAudioSource) -> MusicId {
    let mut hash = blake3::Hasher::new_derive_key("lianyin queue audio source ID v1");
    match source {
        QueueAudioSource::Saved { owner, id, .. } => {
            hash.update(b"saved");
            hash.update(owner.as_bytes());
            hash.update(id.as_bytes());
        }
        QueueAudioSource::Link { url } => {
            hash.update(b"link");
            hash.update(url.as_bytes());
        }
    }
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&hash.finalize().as_bytes()[..16]);
    uuid::Builder::from_custom_bytes(bytes).into_uuid().into()
}

pub(crate) fn local_location(owner: EndpointId, id: Uuid) -> Result<Option<AudioSourceLocation>> {
    let db = AppDb::get();
    if db.get_auth_identity()?.public_key != owner {
        return Ok(None);
    }
    db.list_audio_sources()?
        .into_iter()
        .find(|source| source.id == id)
        .map(|source| Some(source.location))
        .context("Audio source not found.")
}

pub(crate) struct PreparedQueueInput {
    pub(crate) reader: BufferedInput,
    pub(crate) duration_ms: u64,
    pub(crate) position_ms: u64,
}

pub(crate) async fn prepare(
    source: &QueueAudioSource,
    endpoint: Option<&Arc<EndpointServer>>,
    position_ms: u64,
    tasks: &SourceWorkerTasks,
    cancel: &CancellationToken,
) -> Result<PreparedQueueInput, AudioSourceError> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(AudioSourceError::Join),
        result = prepare_input(source, endpoint, position_ms, tasks) => result,
    }
}

async fn prepare_input(
    source: &QueueAudioSource,
    endpoint: Option<&Arc<EndpointServer>>,
    position_ms: u64,
    tasks: &SourceWorkerTasks,
) -> Result<PreparedQueueInput, AudioSourceError> {
    #[cfg(feature = "local-preview")]
    let _ = position_ms;
    let open_network = |id: Uuid, url: &str| -> Result<ZoneInputSource, AudioSourceError> {
        #[cfg(any(
            target_os = "linux",
            target_os = "windows",
            target_os = "macos",
            target_os = "android",
            target_os = "ios"
        ))]
        return Ok(ZoneInputSource::Live(Arc::new(super::network::open(id, url, tasks))));
        #[cfg(not(any(
            target_os = "linux",
            target_os = "windows",
            target_os = "macos",
            target_os = "android",
            target_os = "ios"
        )))]
        {
            let _ = (id, url);
            Err(AudioSourceError::UnsupportedFormat)
        }
    };
    let (opened, duration_ms, position_ms) = match source {
        QueueAudioSource::Link { url } => (open_network(music_id(source).as_uuid(), url)?, 0, 0),
        QueueAudioSource::Saved { owner, id, kind } => {
            match local_location(*owner, *id).map_err(AudioSourceError::RemoteHead)? {
                Some(AudioSourceLocation::Url { url }) if *kind == AudioSourceKind::Network => {
                    let origin = if let Some(endpoint) = endpoint {
                        endpoint.queue_saved_network_input(*id, url.clone()).await
                    } else {
                        None
                    };
                    let input = match origin {
                        Some(result) => ZoneInputSource::Live(result.map_err(AudioSourceError::RemoteHead)?),
                        None => open_network(*id, &url)?,
                    };
                    (input, 0, 0)
                }
                Some(_) => return Err(AudioSourceError::UnsupportedFormat),
                #[cfg(feature = "local-preview")]
                None => return Err(super::peer_read_failure().into()),
                #[cfg(not(feature = "local-preview"))]
                None => {
                    let position_ms = if *kind == AudioSourceKind::File { position_ms } else { 0 };
                    let endpoint = endpoint.ok_or_else(super::peer_read_failure)?;
                    let client = endpoint
                        .request_api()
                        .remote_stream_client(&owner.to_string())
                        .await
                        .map_err(AudioSourceError::RemoteHead)?;
                    let remote = shared::RemoteSource::open(&client, *id, position_ms)
                        .await
                        .map_err(AudioSourceError::RemoteHead)?;
                    if remote.description.kind != *kind {
                        return Err(AudioSourceError::UnsupportedFormat);
                    }
                    let duration_ms = remote.duration_ms;
                    let clock = endpoint.queue_audio_source_clock(*owner).await;
                    let input = remote
                        .start(clock, client, CancellationToken::new(), tasks)
                        .map_err(AudioSourceError::RemoteHead)?;
                    (input, duration_ms, position_ms)
                }
            }
        }
    };
    let mut input = match opened {
        ZoneInputSource::Live(origin) => origin
            .subscribe()
            .await
            .map_err(terminal_error)?
            .with_live_origin(origin),
        #[cfg(not(feature = "local-preview"))]
        ZoneInputSource::SharedFile { reader, .. } => reader,
        _ => return Err(AudioSourceError::UnsupportedFormat),
    };
    input.prepare().await.map_err(terminal_error)?;
    Ok(PreparedQueueInput {
        reader: input,
        duration_ms,
        position_ms,
    })
}

fn terminal_error(outcome: PlaybackSourceOutcome) -> AudioSourceError {
    match outcome {
        PlaybackSourceOutcome::Failed(failure) => failure.into(),
        PlaybackSourceOutcome::Cancelled => AudioSourceError::Join,
        PlaybackSourceOutcome::Completed => AudioSourceError::UnsupportedFormat,
    }
}
