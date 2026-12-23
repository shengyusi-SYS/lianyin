//! A single on-demand loopback listener per host. Zone owns admission and playback.
use axum::{
    Json, Router,
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use futures_util::TryStreamExt;
use lianyin_share::structs::zone_control::ZoneTarget;
use lianyin_share::structs::{
    audio_input::{AudioInputRequest, AudioInputRequestStatus, FilePlaybackBehavior, PcmInputFormat},
    invoke::{GetAudioInputInvoke, LocalAudioReceiver, ReceiverAction, StopAudioInputInvoke},
    request::PlaybackSourceOutcome,
    sync_types::SyncSampleFormat,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    sync::Arc,
    time::Duration,
};
use tokio::sync::{Mutex, oneshot};
use tokio_util::{io::StreamReader, sync::CancellationToken};
use uuid::Uuid;

use crate::{
    handler::Handler,
    local_audio_stream,
    music_player::{
        audio_input::{buffered::InputCancellation, live::LiveInput},
        sync::queue_depth::precise_producer_chunk_frames,
    },
};

#[cfg(not(feature = "local-preview"))]
mod private;

#[derive(Default)]
pub(crate) struct Receivers {
    listener: Option<(String, CancellationToken)>,
    zones: HashMap<ZoneTarget, Arc<Session>>,
}
struct Session {
    membership: Option<Uuid>,
    connection: LocalAudioReceiver,
    closed: CancellationToken,
    uploads: Mutex<VecDeque<Upload>>,
}

struct Upload {
    id: Uuid,
    // A remote upload can finish long before the host finishes presenting it.
    presented: bool,
    ended: bool,
    cancel: InputCancellation,
    writer: Option<local_audio_stream::Writer>,
}

impl Upload {
    fn finish(&mut self) {
        self.ended = true;
        self.cancel.cancel();
    }
}

impl Receivers {
    pub(crate) async fn manage(
        host: &Handler,
        zone: ZoneTarget,
        action: ReceiverAction,
    ) -> anyhow::Result<Option<LocalAudioReceiver>> {
        if action == ReceiverAction::Stop {
            let session = host.local_audio_receivers.lock().await.disconnect(&zone);
            if let Some(session) = session {
                session.close(host).await?
            }
            return Ok(None);
        }
        let membership = if host.media_is_local(&zone) {
            host.ensure_zone_exists_and_controllable(&zone.zone_id).await?;
            None
        } else {
            Some(host.media_joined_member(&zone)?)
        };
        {
            let mut registry = host.local_audio_receivers.lock().await;
            if registry.zones.get(&zone).is_some_and(|s| s.membership != membership) {
                registry.disconnect(&zone);
            }
            if let Some(session) = registry.zones.get(&zone) {
                return Ok(Some(session.connection.clone()));
            }
            if action == ReceiverAction::Status {
                return Ok(None);
            }
        }
        // Only a joined receiver needs an ongoing grant when its panel is closed.
        #[cfg(not(feature = "local-preview"))]
        let events = if let Some(id) = membership {
            Some(private::member_events(host, &zone, id).await?)
        } else {
            None
        };
        #[cfg(feature = "local-preview")]
        anyhow::ensure!(membership.is_none(), "Choose a hosted region");
        let mut registry = host.local_audio_receivers.lock().await;
        if let Some(existing) = registry.zones.get(&zone) {
            return Ok(Some(existing.connection.clone()));
        }
        if let Some(id) = membership {
            host.db.with_zone_playback_membership(&zone, id, || Ok(()))?;
        }
        let session = registry.start(host, zone.clone(), membership).await?;
        #[cfg(not(feature = "local-preview"))]
        if let Some(events) = events {
            private::watch_member(host, zone, &session, events);
        }
        Ok(Some(session.connection.clone()))
    }

    async fn start(
        &mut self,
        host: &Handler,
        zone: ZoneTarget,
        membership: Option<Uuid>,
    ) -> anyhow::Result<Arc<Session>> {
        anyhow::ensure!(!cfg!(target_os = "ios"), "Local audio reception unavailable");
        if self.listener.is_none() {
            let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
            let url = format!("http://{}/v1", listener.local_addr()?);
            let stop = host.shutdown_requested.child_token();
            self.listener = Some((url, stop.clone()));
            let app = Router::new()
                .route("/v1/inputs", post(create))
                .route("/v1/inputs/{id}", get(status).delete(remove))
                .route("/v1/inputs/{id}/audio", post(audio))
                .route("/v1/inputs/{id}/track", post(track))
                .route("/v1/inputs/{id}/track/{track_id}", axum::routing::patch(position))
                .route("/v1/inputs/{id}/track/{track_id}/cover", axum::routing::put(cover))
                .with_state(host.clone());
            tokio::spawn(async move {
                if let Err(error) = axum::serve(listener, app)
                    .with_graceful_shutdown(stop.cancelled_owned())
                    .await
                {
                    tracing::warn!(%error,"Local audio listener stopped");
                }
            });
        }
        let (url, stop) = self.listener.as_ref().unwrap();
        let connection = LocalAudioReceiver {
            target: zone.clone(),
            url: url.clone(),
            token: Uuid::new_v4().to_string(),
        };
        let session = Arc::new(Session {
            membership,
            connection,
            closed: stop.child_token(),
            uploads: Default::default(),
        });
        self.zones.insert(zone, session.clone());
        Ok(session)
    }

    pub(crate) fn forget(&mut self, zone: &ZoneTarget) {
        self.disconnect(zone);
    }

    fn disconnect(&mut self, zone: &ZoneTarget) -> Option<Arc<Session>> {
        let session = self.zones.remove(zone)?;
        session.closed.cancel();
        if self.zones.is_empty()
            && let Some((_, stop)) = self.listener.take()
        {
            stop.cancel()
        }
        Some(session)
    }
}

impl Session {
    async fn close(&self, host: &Handler) -> anyhow::Result<()> {
        let zone = &self.connection.target;
        let mut result = Ok(());
        for upload in std::mem::take(&mut *self.uploads.lock().await) {
            let done = if self.membership.is_some() {
                upload.ended
            } else {
                upload.cancel.is_cancelled()
            };
            if !done
                && let Err(err) = host
                    .stop_audio_input(StopAudioInputInvoke {
                        host: Some(zone.host_endpoint_id),
                        zone_id: zone.zone_id.clone(),
                        id: upload.id,
                    })
                    .await
                && !matches!(
                    err.downcast_ref::<lianyin_share::structs::zone_control::ZoneAccessError>(),
                    Some(lianyin_share::structs::zone_control::ZoneAccessError::OperationUnknown)
                )
            {
                result = Err(err);
            }
        }
        result
    }
}

type Failure = (StatusCode, Json<Value>);
type Reply = Result<Json<Value>, Failure>;
fn error(status: StatusCode, code: &str) -> Failure {
    (status, Json(json!({"error":code})))
}
fn stale() -> Failure {
    error(StatusCode::NOT_FOUND, "input_expired")
}
fn conflict() -> Failure {
    error(StatusCode::CONFLICT, "input_conflict")
}
fn zone_failure(err: anyhow::Error) -> Failure {
    use lianyin_share::structs::zone_control::ZoneAccessError::*;
    match err.downcast_ref::<lianyin_share::structs::zone_control::ZoneAccessError>() {
        Some(CapabilityDenied) => error(StatusCode::FORBIDDEN, "overlay_denied"),
        Some(NotMember) => error(StatusCode::FORBIDDEN, "not_member"),
        Some(ZoneGone | StaleRevision) => error(StatusCode::GONE, "zone_gone"),
        Some(Unsupported) => error(StatusCode::NOT_IMPLEMENTED, "overlay_unsupported"),
        Some(OperationUnknown) => stale(),
        Some(InvalidRequest) => invalid(),
        Some(AlreadyCommitted | Conflict) => conflict(),
        Some(HostUnavailable) | None => error(StatusCode::BAD_GATEWAY, "host_unavailable"),
    }
}
fn invalid() -> Failure {
    error(StatusCode::BAD_REQUEST, "invalid_format")
}

async fn session(host: &Handler, headers: &HeaderMap) -> Result<Arc<Session>, Failure> {
    let denied = || error(StatusCode::UNAUTHORIZED, "invalid_credentials");
    let token = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .ok_or_else(denied)?;
    let session = host
        .local_audio_receivers
        .lock()
        .await
        .zones
        .values()
        .find(|s| !s.closed.is_cancelled() && s.connection.token == token)
        .cloned()
        .ok_or_else(denied)?;
    if let Some(member) = session.membership {
        host.db
            .with_zone_playback_membership(&session.connection.target, member, || Ok(()))
            .map_err(|_| denied())?;
    }
    Ok(session)
}

#[derive(Deserialize)]
struct Create {
    #[serde(default)]
    behavior: FilePlaybackBehavior,
    #[serde(flatten)]
    format: PcmInputFormat,
}

async fn create(
    State(host): State<Handler>,
    headers: HeaderMap,
    params: Result<Json<Create>, axum::extract::rejection::JsonRejection>,
) -> Reply {
    let session = session(&host, &headers).await?;
    let Json(Create { format, behavior }) = params.map_err(|_| invalid())?;
    let frames = precise_producer_chunk_frames(format.sample_rate).ok_or_else(invalid)?;
    if !(1..=8).contains(&format.channels) {
        return Err(invalid());
    }
    let (feed, input) = LiveInput::pcm(
        SyncSampleFormat::new(format.sample_rate, 32, format.channels),
        format.layout,
    )
    .map_err(|_| invalid())?;
    let cancel = input.cancellation();
    let mut uploads = session.uploads.lock().await;
    if session.closed.is_cancelled() {
        return Err(stale());
    }
    let target = &session.connection.target;
    let denied = || error(StatusCode::FORBIDDEN, "zone_unavailable");
    let request = if host.media_is_local(target) {
        host.submit_local_audio(target.zone_id.clone(), input, behavior.purpose())
            .await
            .map_err(|_| denied())?
    } else {
        #[cfg(feature = "local-preview")]
        return Err(denied());
        #[cfg(not(feature = "local-preview"))]
        private::send_overlay(&host, &session, input, behavior).await?
    };
    let (writer, reader) = oneshot::channel::<local_audio_stream::Upload>();
    // Keep ownership for the same recent results as Zone, including long-lived backgrounds.
    let mut ended = 0;
    for i in (0..uploads.len()).rev() {
        let item = &uploads[i];
        if item.ended || (item.cancel.is_cancelled() && !item.presented) {
            ended += 1;
            if ended > 64 {
                uploads.remove(i);
            }
        }
    }
    uploads.push_back(Upload {
        id: request.id,
        presented: false,
        ended: false,
        cancel: cancel.clone(),
        writer: Some(writer),
    });
    drop(uploads);
    let closed = session.closed.clone();
    tokio::spawn(async move {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        let (body, reply) = tokio::select! {
            _=closed.cancelled()=>return,
            _=cancel.cancelled()=>return,
            _=tokio::time::sleep_until(deadline)=>{feed.finish(local_audio_stream::read_failure(std::io::ErrorKind::TimedOut.into()));return},
            result=reader=>match result{Ok(pair)=>pair,Err(_)=>return},
        };
        let stream = StreamReader::new(body.into_data_stream().map_err(std::io::Error::other));
        let outcome = tokio::select! {
            _=closed.cancelled()=>PlaybackSourceOutcome::Cancelled,
            result=local_audio_stream::receive(stream,format,frames,&feed,&cancel,deadline)=>result,
        };
        feed.finish(outcome);
        let _ = reply.send(outcome);
    });
    Ok(receipt(&session, request))
}

async fn audio(
    State(host): State<Handler>,
    headers: HeaderMap,
    path: Result<Path<Uuid>, axum::extract::rejection::PathRejection>,
    body: Body,
) -> Reply {
    let Path(id) = path.map_err(|_| invalid())?;
    let session = session(&host, &headers).await?;
    if headers.get("content-type").and_then(|h| h.to_str().ok()) != Some("application/octet-stream") {
        return Err(invalid());
    }
    let writer = session
        .uploads
        .lock()
        .await
        .iter_mut()
        .find(|u| u.id == id)
        .ok_or_else(stale)?
        .writer
        .take()
        .ok_or_else(conflict)?;
    let (reply, result) = oneshot::channel();
    writer.send((body, reply)).map_err(|_| stale())?;
    match result.await.map_err(|_| stale())? {
        PlaybackSourceOutcome::Completed => Ok(Json(json!({"id":id}))),
        PlaybackSourceOutcome::Cancelled => Err(conflict()),
        _ => Err(invalid()),
    }
}

impl Session {
    async fn request(&self, host: &Handler, id: Uuid) -> Result<AudioInputRequest, Failure> {
        if !self.uploads.lock().await.iter().any(|u| u.id == id) {
            return Err(stale());
        }
        let request = host
            .get_audio_input(GetAudioInputInvoke {
                host: Some(self.connection.target.host_endpoint_id),
                zone_id: self.connection.target.zone_id.clone(),
                id,
            })
            .await
            .map_err(zone_failure)?
            .ok_or_else(stale)?;
        if matches!(request.status, AudioInputRequestStatus::Ended { .. }) {
            self.finish(id).await;
        }
        Ok(request)
    }

    async fn finish(&self, id: Uuid) {
        if let Some(upload) = self.uploads.lock().await.iter_mut().find(|u| u.id == id) {
            upload.finish();
        }
    }
}
async fn status(
    State(host): State<Handler>,
    headers: HeaderMap,
    path: Result<Path<Uuid>, axum::extract::rejection::PathRejection>,
) -> Reply {
    let Path(id) = path.map_err(|_| invalid())?;
    let s = session(&host, &headers).await?;
    Ok(receipt(&s, s.request(&host, id).await?))
}
async fn remove(
    State(host): State<Handler>,
    headers: HeaderMap,
    path: Result<Path<Uuid>, axum::extract::rejection::PathRejection>,
) -> Reply {
    let Path(id) = path.map_err(|_| invalid())?;
    let s = session(&host, &headers).await?;
    let mut request = s.request(&host, id).await?;
    if !matches!(request.status, AudioInputRequestStatus::Ended { .. }) {
        request = host
            .stop_audio_input(StopAudioInputInvoke {
                host: Some(s.connection.target.host_endpoint_id),
                zone_id: s.connection.target.zone_id.clone(),
                id,
            })
            .await
            .map_err(zone_failure)?
            .ok_or_else(stale)?;
        s.finish(id).await;
    }
    Ok(receipt(&s, request))
}

fn receipt(session: &Session, request: AudioInputRequest) -> Json<Value> {
    let mut value = json!(request);
    value["target"] = json!(session.connection.target);
    Json(value)
}

use crate::music_player::types::InputTrackChange;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Track {
    title: String,
    artist: Option<String>,
    album: Option<String>,
    duration_ms: Option<u64>,
    position_ms: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Position {
    position_ms: u64,
}

impl Session {
    async fn update(&self, host: &Handler, id: Uuid, change: InputTrackChange) -> Reply {
        if self.membership.is_some() {
            return Err(conflict());
        }
        if !self.uploads.lock().await.iter().any(|u| u.id == id) {
            return Err(stale());
        }
        let request = host
            .music_player_controller
            .update_input_track(self.connection.target.zone_id.clone(), id, change)
            .await
            .map_err(|_| stale())?
            .ok_or_else(conflict)?;
        Ok(Json(json!({"track_id":request.track_id})))
    }
}

async fn track(
    State(host): State<Handler>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    params: Result<Json<Option<Track>>, axum::extract::rejection::JsonRejection>,
) -> Reply {
    let s = session(&host, &headers).await?;
    let change = if let Some(t) = params.map_err(|_| invalid())?.0 {
        let name = |value: &str| lianyin_share::user_text::normalize_required_name(value).map_err(|_| invalid());
        InputTrackChange::Start {
            title: name(&t.title)?,
            artist: t.artist.as_deref().map(name).transpose()?,
            album: t.album.as_deref().map(name).transpose()?,
            duration_ms: t.duration_ms,
            position_ms: t.position_ms,
        }
    } else {
        InputTrackChange::Clear
    };
    s.update(&host, id, change).await
}

async fn position(
    State(host): State<Handler>,
    headers: HeaderMap,
    Path((id, track_id)): Path<(Uuid, Uuid)>,
    params: Result<Json<Position>, axum::extract::rejection::JsonRejection>,
) -> Reply {
    let s = session(&host, &headers).await?;
    s.update(
        &host,
        id,
        InputTrackChange::Position {
            track_id,
            position_ms: params.map_err(|_| invalid())?.0.position_ms,
        },
    )
    .await
}

async fn cover(
    State(host): State<Handler>,
    headers: HeaderMap,
    Path((id, track_id)): Path<(Uuid, Uuid)>,
    body: Body,
) -> Reply {
    let s = session(&host, &headers).await?;
    if s.request(&host, id).await?.track_id != Some(track_id) {
        return Err(conflict());
    }
    let data = axum::body::to_bytes(body, 8 * 1024 * 1024)
        .await
        .map_err(|_| invalid())?;
    let change = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
        let webp = lianyin_media::metadata::convert_cover_to_webp(&data)?;
        let hash = format!("live-{}", Uuid::new_v4().simple());
        let file = temporary_input_cover(&hash)?;
        lianyin_share::save_cover_to_disk(&hash, &webp)?;
        Ok(InputTrackChange::Cover { track_id, hash, file })
    })
    .await
    .map_err(|_| conflict())?
    .map_err(|error| {
        tracing::debug!(%error, "input artwork rejected");
        invalid()
    })?;
    s.update(&host, id, change).await
}

pub(crate) fn temporary_input_cover(hash: &str) -> anyhow::Result<tempfile::TempPath> {
    anyhow::ensure!(
        hash.strip_prefix("live-").is_some_and(|s| Uuid::parse_str(s).is_ok())
            && lianyin_share::is_valid_cover_hash(hash),
        "invalid input cover reference"
    );
    Ok(tempfile::TempPath::try_from_path(
        lianyin_share::covers_dir().join("liv").join(format!("{hash}.webp")),
    )?)
}
