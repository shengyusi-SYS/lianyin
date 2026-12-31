//! Diagnostics at the source-body / H3-consumer boundary. Yielded bytes have
//! been handed to the transport, not acknowledged by the receiving device.
use axum::http::HeaderMap;
#[cfg(not(feature = "local-preview"))]
use axum::{body::Body, response::Response};
#[cfg(all(test, not(feature = "local-preview")))]
pub(crate) use transport::MediaRequest;
#[cfg(not(feature = "local-preview"))]
mod body;
#[cfg(not(feature = "local-preview"))]
use body::{AudioTransferBody, BodyIdentity};

#[cfg(not(feature = "local-preview"))]
mod connection_quality;
#[cfg(not(feature = "local-preview"))]
mod transport;
#[cfg(not(feature = "local-preview"))]
pub(crate) use connection_quality::{ConnectionKey, ConnectionWindow};
#[cfg(not(feature = "local-preview"))]
pub(crate) use transport::{AudioHttp, MediaBinding, RequestBinding, RequestSide, TransportSample};

#[cfg(not(feature = "local-preview"))]
#[derive(Debug)]
pub(crate) struct TransferObservation {
    pub transfer_id: String,
    pub side: RequestSide,
    pub upstream_transfer_id: Option<String>,
    pub source: &'static str,
    pub connection: Option<ConnectionKey>,
    pub handoff: Option<transport::OutputHandoff>,
    pub range: Option<(u64, u64)>,
    pub expected_bytes: Option<u64>,
    pub body_bytes: u64,
    pub first_poll_ms: Option<u64>,
    pub first_byte_ms: Option<u64>,
    pub elapsed_ms: u64,
    pub source_wait_ms: u64,
    pub max_source_wait_ms: u64,
    pub max_consumer_gap_ms: u64,
    pub waiting_for: &'static str,
    pub outcome: &'static str,
}

pub(crate) const TRANSFER_HEADER: &str = "x-lianyin-audio-transfer";
#[cfg(not(feature = "local-preview"))]
pub(crate) const ZONE_OVERLAY: &str = "zone_overlay";

/// Only accept our ephemeral identifier, never log arbitrary remote header text.
pub(crate) fn transfer_id(headers: &HeaderMap) -> Option<String> {
    headers
        .get(TRANSFER_HEADER)?
        .to_str()
        .ok()
        .filter(|value| value.len() == 32 && value.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .map(str::to_owned)
}

pub(crate) fn new_id() -> String {
    uuid::Uuid::now_v7().simple().to_string()
}

#[cfg(not(feature = "local-preview"))]
pub(crate) fn request_id() -> String {
    transport::incoming().map(|incoming| incoming.id).unwrap_or_else(new_id)
}

#[cfg(not(feature = "local-preview"))]
pub(crate) fn observe_response(response: Response, source: &'static str) -> Response {
    let (mut parts, body) = response.into_parts();
    let forwarded_id = transfer_id(&parts.headers);
    let (id, weak, binding) = transport::incoming()
        .map(|incoming| (incoming.id, Some(incoming.weak), incoming.binding))
        .unwrap_or_else(|| (new_id(), None, RequestBinding::default()));
    if let Ok(value) = id.parse() {
        parts.headers.insert(TRANSFER_HEADER, value);
    }
    let origin_transfer_id = forwarded_id.filter(|origin| *origin != id);
    let expected = parts
        .headers
        .get("content-length")
        .and_then(|v| v.to_str().ok()?.parse().ok());
    let range = parts
        .headers
        .get("content-range")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("bytes "))
        .and_then(|v| v.split_once('/'))
        .and_then(|(interval, _)| interval.split_once('-'))
        .and_then(|(start, end)| Some((start.parse::<u64>().ok()?, end.parse::<u64>().ok()?)));
    let identity = BodyIdentity {
        id,
        source,
        side: RequestSide::Server,
        upstream: origin_transfer_id,
        binding,
        expected,
        range,
    };
    Response::from_parts(parts, Body::new(AudioTransferBody::new(body, identity, weak)))
}

#[cfg(not(feature = "local-preview"))]
pub(crate) fn outgoing_body<B>(
    body: B,
    id: String,
    source: &'static str,
    binding: RequestBinding,
) -> AudioTransferBody<B> {
    let identity = BodyIdentity {
        id,
        source,
        side: RequestSide::Client,
        upstream: None,
        binding,
        expected: None,
        range: None,
    };
    AudioTransferBody::new(body, identity, None)
}

#[cfg(not(feature = "local-preview"))]
pub(crate) fn incoming_body(
    body: Body,
    source: &'static str,
    execution: Option<crate::music_player::types::StreamExecutionTuple>,
) -> AudioTransferBody<Body> {
    let (id, weak, binding) = transport::incoming()
        .map(|request| (request.id, Some(request.weak), request.binding))
        .unwrap_or_else(|| (new_id(), None, RequestBinding::default()));
    if let Some(execution) = execution {
        binding.identify_stream(execution);
    }
    let identity = BodyIdentity {
        id,
        source,
        side: RequestSide::Server,
        upstream: None,
        binding,
        expected: None,
        range: None,
    };
    AudioTransferBody::new(body, identity, weak)
}

#[cfg(all(test, not(feature = "local-preview")))]
#[path = "audio_transfer/private_tests/tests.rs"]
mod tests;

#[cfg(all(test, not(feature = "local-preview")))]
#[path = "audio_transfer/private_tests/range_network_tests.rs"]
mod range_network_tests;
