//! Original-byte HTTP boundary shared by decoder readers and origin delivery.
use super::{ExternalSourceError, ExternalVersion, REQUEST_TIMEOUT, check_status};
use crate::db::AppDb;
use anyhow::{Result, ensure};
use lianyin_share::structs::{
    external_source::ExternalSourceKind,
    music::MusicId,
    resource::{ResourceInstanceId, ResourceReadConstraint},
};
use reqwest::{Response, header};
use tokio::time::{Instant, timeout_at};

/// A discovery reader has a root/version boundary but no adopted catalog yet.
/// It is used only for tag extraction and cannot publish a playable resource.
#[derive(Clone)]
pub(crate) struct ExternalSourceRead {
    root: String,
    root_revision: u64,
    native: String,
    pub(crate) version: ExternalVersion,
    pub(crate) file_size: u64,
}

impl ExternalSourceRead {
    pub(crate) async fn open(db: &AppDb, root: &str, revision: u64, native: &str) -> Result<Self> {
        ensure!(
            db.external_root_revision(root)? == Some(revision),
            crate::db::CatalogSourceChanged
        );
        let config = db
            .external_source_config(root)?
            .ok_or(ExternalSourceError::Unavailable)?;
        let version = ExternalReadTarget::observe(&config.connection, native).await?;
        ensure!(
            db.external_root_revision(root)? == Some(revision),
            crate::db::CatalogSourceChanged
        );
        Ok(Self {
            root: root.to_owned(),
            root_revision: revision,
            native: native.to_owned(),
            file_size: version.size.ok_or(ExternalSourceError::Protocol)?,
            version,
        })
    }

    pub(crate) async fn range(&self, db: &AppDb, start: u64, end: u64) -> Result<Response> {
        ensure!(
            db.external_root_revision(&self.root)? == Some(self.root_revision),
            crate::db::CatalogSourceChanged
        );
        let config = db
            .external_source_config(&self.root)?
            .ok_or(ExternalSourceError::Unavailable)?;
        let response = original_range(
            &config.connection,
            &self.native,
            &self.version,
            self.file_size,
            start,
            end,
        )
        .await?;
        ensure!(
            db.external_root_revision(&self.root)? == Some(self.root_revision),
            crate::db::CatalogSourceChanged
        );
        Ok(response)
    }
}

/// Contains no URL or credential. Reopening rechecks the local root and instance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExternalReadTarget {
    pub(crate) music_id: MusicId,
    pub(crate) instance_id: ResourceInstanceId,
    pub(crate) revision: u64,
    pub(crate) version: ExternalVersion,
    pub(crate) file_size: u64,
    pub(crate) resource: ResourceReadConstraint,
}
impl ExternalReadTarget {
    pub(crate) fn pins_file_bytes(&self, resource: &lianyin_share::structs::resource::ResourceReadConstraint) -> bool {
        resource.content_key.is_some()
            || self
                .version
                .etag
                .as_ref()
                .is_some_and(|tag| tag.starts_with('"') && tag.ends_with('"') && tag.len() >= 2)
    }

    pub(crate) async fn open(
        db: &AppDb,
        music_id: MusicId,
        instance_id: ResourceInstanceId,
        constraint: ResourceReadConstraint,
        selected_revision: Option<u64>,
    ) -> Result<Self> {
        Self::open_with_observation(db, music_id, instance_id, constraint, selected_revision, None).await
    }

    /// Only the catalog worker supplies a byte observation from this same item.
    /// Normal playback still observes the source, and every Range keeps validators.
    pub(super) async fn open_with_observation(
        db: &AppDb,
        music_id: MusicId,
        instance_id: ResourceInstanceId,
        constraint: ResourceReadConstraint,
        selected_revision: Option<u64>,
        observed: Option<ExternalVersion>,
    ) -> Result<Self> {
        let resource = db
            .external_resource(instance_id)?
            .ok_or(ExternalSourceError::Unavailable)?;
        if selected_revision.is_some_and(|revision| revision != resource.revision) {
            return Err(ExternalSourceError::VersionChanged.into());
        }
        let actual = ResourceReadConstraint {
            version: Some(lianyin_share::structs::resource::ResourceReadVersion::External {
                revision: resource.revision,
            }),
            instance_id: Some(instance_id),
            content_key: resource.content_key.clone(),
        };
        if !constraint.accepts(&actual) || !db.external_resource_qualifies(&music_id, instance_id, &actual)? {
            return Err(ExternalSourceError::Unavailable.into());
        }
        let config = db
            .external_source_config(&resource.root_id)?
            .ok_or(ExternalSourceError::Unavailable)?;
        let version = match observed {
            Some(version) => version,
            None => match Self::observe(&config.connection, &resource.native_id).await {
                Ok(version) => version,
                Err(error) => {
                    if matches!(
                        error.downcast_ref::<ExternalSourceError>(),
                        Some(ExternalSourceError::Missing)
                    ) {
                        db.mark_external_missing(instance_id, resource.revision, &resource.version)?;
                    }
                    return Err(error);
                }
            },
        };
        let size = version.size.ok_or(ExternalSourceError::Protocol)?;
        if resource.version.size.is_some_and(|old| old != size)
            || resource
                .version
                .etag
                .as_ref()
                .zip(version.etag.as_ref())
                .is_some_and(|(a, b)| a != b)
            || resource
                .version
                .last_modified
                .as_ref()
                .zip(version.last_modified.as_ref())
                .is_some_and(|(a, b)| a != b)
        {
            return Err(ExternalSourceError::VersionChanged.into());
        }
        db.pin_external_version(&music_id, &actual, instance_id, resource.revision, &version)?;
        Ok(Self {
            music_id,
            instance_id,
            revision: resource.revision,
            version,
            file_size: size,
            resource: actual,
        })
    }
    #[tracing::instrument(name = "diagnostic_context", skip_all, fields(stage = "observe_version", item_key = %crate::favorite_sync::catalog_update::diagnostics::item_key(native)))]
    pub(crate) async fn observe(
        connection: &lianyin_share::structs::external_source::ExternalSourceConnection,
        native: &str,
    ) -> Result<ExternalVersion> {
        let request = match connection.kind {
            ExternalSourceKind::Navidrome => {
                super::navidrome::request(connection, "stream")?.query(&[("id", native), ("format", "raw")])
            }
            ExternalSourceKind::WebDav => super::webdav::request(connection, native)?,
        };
        let deadline = Instant::now() + REQUEST_TIMEOUT;
        let response = request
            .timeout(REQUEST_TIMEOUT)
            .header(header::ACCEPT_ENCODING, "identity")
            .header(header::RANGE, "bytes=0-0")
            .send()
            .await
            .map_err(super::transport_error)?;
        let response = check_stream_response(connection.kind, response, deadline).await?;
        let (start, end, size) = content_range(&response)?;
        if start != 0 || end != 0 || size == 0 {
            return Err(ExternalSourceError::UnsupportedRange.into());
        }
        let version = response_version(&response, size)?;
        let body = response.bytes().await.map_err(super::transport_error)?;
        if body.len() != 1 {
            return Err(ExternalSourceError::Protocol.into());
        }
        Ok(version)
    }
    pub(crate) async fn range(&self, db: &AppDb, start: u64, end: u64) -> Result<Response> {
        let resource = db
            .external_resource(self.instance_id)?
            .ok_or(ExternalSourceError::Unavailable)?;
        if resource.revision != self.revision {
            return Err(ExternalSourceError::VersionChanged.into());
        }
        let config = db
            .external_source_config(&resource.root_id)?
            .ok_or(ExternalSourceError::Unavailable)?;
        let response = original_range(
            &config.connection,
            &resource.native_id,
            &self.version,
            self.file_size,
            start,
            end,
        )
        .await;
        if response.as_ref().err().is_some_and(|e| {
            matches!(
                e.downcast_ref::<ExternalSourceError>(),
                Some(ExternalSourceError::Missing)
            )
        }) {
            db.mark_external_missing(self.instance_id, self.revision, &self.version)?;
        }
        let response = response?;
        let version = response_version(&response, self.file_size)?;
        db.pin_external_version(
            &self.music_id,
            &self.resource,
            self.instance_id,
            self.revision,
            &version,
        )?;
        Ok(response)
    }
}

/// Both discovery and catalog readers share HTTP validators and range semantics.
async fn original_range(
    connection: &lianyin_share::structs::external_source::ExternalSourceConnection,
    native: &str,
    selected: &ExternalVersion,
    size: u64,
    start: u64,
    end: u64,
) -> Result<Response> {
    if start > end || end >= size {
        return Err(ExternalSourceError::UnsupportedRange.into());
    }
    let mut request = match connection.kind {
        ExternalSourceKind::Navidrome => {
            super::navidrome::request(connection, "stream")?.query(&[("id", native), ("format", "raw")])
        }
        ExternalSourceKind::WebDav => super::webdav::request(connection, native)?,
    }
    .header(header::ACCEPT_ENCODING, "identity")
    .header(header::RANGE, format!("bytes={start}-{end}"));
    if let Some(etag) = selected.etag.as_ref().filter(|e| !e.starts_with("W/")) {
        request = request.header(header::IF_MATCH, etag);
    } else if let Some(modified) = &selected.last_modified {
        request = request.header(header::IF_UNMODIFIED_SINCE, modified);
    }
    let deadline = Instant::now() + REQUEST_TIMEOUT;
    let response = request.send().await.map_err(super::transport_error)?;
    let response = check_stream_response(connection.kind, response, deadline).await?;
    if content_range(&response)? != (start, end, size) {
        return Err(ExternalSourceError::UnsupportedRange.into());
    }
    let version = response_version(&response, size)?;
    if selected.etag.is_some() && version.etag != selected.etag
        || selected.last_modified.is_some() && version.last_modified != selected.last_modified
    {
        return Err(ExternalSourceError::VersionChanged.into());
    }
    Ok(response)
}
async fn check_stream_response(kind: ExternalSourceKind, response: Response, deadline: Instant) -> Result<Response> {
    check_status(response.status())?;
    // Subsonic raw endpoints also return API errors as HTTP 200 JSON.
    // An ignored Range with an audio body must still fail without downloading it.
    if kind == ExternalSourceKind::Navidrome
        && response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| {
                value
                    .split(';')
                    .next()
                    .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/json"))
            })
    {
        let body = timeout_at(deadline, response.bytes())
            .await
            .map_err(|_| ExternalSourceError::Timeout)?
            .map_err(super::transport_error)?;
        return Err(super::navidrome::decode_response(&body)
            .err()
            .unwrap_or(ExternalSourceError::Protocol)
            .into());
    }
    Ok(response)
}

fn response_version(response: &Response, size: u64) -> Result<ExternalVersion> {
    if response
        .headers()
        .get(header::CONTENT_ENCODING)
        .is_some_and(|v| v != "identity")
    {
        return Err(ExternalSourceError::UnsupportedRange.into());
    }
    let value = |key: header::HeaderName| -> Result<Option<String>> {
        response
            .headers()
            .get(key)
            .map(|h| {
                h.to_str()
                    .map(str::to_owned)
                    .map_err(|_| ExternalSourceError::Protocol.into())
            })
            .transpose()
    };
    Ok(ExternalVersion {
        byte_observed: true,
        size: Some(size),
        etag: value(header::ETAG)?.filter(|value| !value.starts_with("W/")),
        last_modified: value(header::LAST_MODIFIED)?,
    })
}
fn content_range(response: &Response) -> Result<(u64, u64, u64)> {
    if response.status() != reqwest::StatusCode::PARTIAL_CONTENT {
        return Err(ExternalSourceError::UnsupportedRange.into());
    }
    let range = response
        .headers()
        .get(header::CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("bytes "))
        .ok_or(ExternalSourceError::UnsupportedRange)?;
    let (interval, size) = range.split_once('/').ok_or(ExternalSourceError::Protocol)?;
    let (start, end) = interval.split_once('-').ok_or(ExternalSourceError::Protocol)?;
    let parse = |v: &str| v.parse::<u64>().map_err(|_| ExternalSourceError::Protocol);
    let (start, end, size) = (parse(start)?, parse(end)?, parse(size)?);
    if start > end || end >= size || response.content_length().is_some_and(|n| n != end - start + 1) {
        return Err(ExternalSourceError::Protocol.into());
    }
    Ok((start, end, size))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, body::Body, response::Response as ServerResponse, routing::get};
    use lianyin_share::structs::external_source::ExternalSourceConnection;
    use std::time::Duration;

    // T2: exercise the actual response body deadline over a loopback HTTP connection.
    #[tokio::test]
    async fn audio_range_with_progress_survives_metadata_deadline() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let connection = ExternalSourceConnection {
            kind: ExternalSourceKind::WebDav,
            server_url: format!("http://{}/", listener.local_addr().unwrap()),
            username: "test".into(),
            password: "test".into(),
            music_folder_id: None,
        };
        let (sender, receiver) = tokio::sync::mpsc::channel::<bytes::Bytes>(1);
        sender.send(bytes::Bytes::from_static(b"a")).await.unwrap();
        let receiver = std::sync::Arc::new(tokio::sync::Mutex::new(Some(receiver)));
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                Router::new().route(
                    "/audio",
                    get(move || async move {
                        let receiver = receiver.lock().await.take().unwrap();
                        let chunks = futures_util::stream::unfold(receiver, |mut receiver| async move {
                            receiver
                                .recv()
                                .await
                                .map(|chunk| (Ok::<_, std::io::Error>(chunk), receiver))
                        });
                        ServerResponse::builder()
                            .status(206)
                            .header(header::CONTENT_RANGE, "bytes 0-5/6")
                            .header(header::CONTENT_LENGTH, 6)
                            .body(Body::from_stream(chunks))
                            .unwrap()
                    }),
                ),
            )
            .await
            .unwrap();
        });

        let mut response = original_range(&connection, "audio", &ExternalVersion::default(), 6, 0, 5)
            .await
            .unwrap();
        assert_eq!(response.chunk().await.unwrap().unwrap(), "a");
        for chunk in [b"b", b"c", b"d", b"e"] {
            let next_chunk = response.chunk();
            tokio::pin!(next_chunk);
            assert!(futures_util::poll!(&mut next_chunk).is_pending());
            tokio::time::pause();
            tokio::time::advance(Duration::from_secs(8)).await;
            tokio::time::resume();
            sender.send(bytes::Bytes::from_static(chunk)).await.unwrap();
            assert_eq!(next_chunk.await.unwrap().unwrap().as_ref(), chunk);
        }

        let stalled_chunk = response.chunk();
        tokio::pin!(stalled_chunk);
        assert!(futures_util::poll!(&mut stalled_chunk).is_pending());
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(31)).await;
        assert!(stalled_chunk.await.unwrap_err().is_timeout());
        server.abort();
    }
}
