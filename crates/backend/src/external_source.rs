//! Two concrete source adapters. Connection credentials stay on the ingress device.
mod config;
mod continuity;
pub(crate) mod http;
pub(crate) mod navidrome;
pub(crate) mod update;
pub(crate) mod webdav;
pub(crate) use config::{ExternalLibraryBinding, ExternalSourceProfile, ExternalSourceStore};

use lianyin_share::structs::{external_source::ExternalSourceConnection, music::Music};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct ExternalSourceConfig {
    pub connection: ExternalSourceConnection,
    pub auto_update: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct ExternalEntry {
    pub native_id: String,
    pub music: Music,
    pub version: ExternalVersion,
}

/// Service validators have no relationship to local filesystem timestamps or digests.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ExternalVersion {
    #[serde(default)]
    pub byte_observed: bool,
    pub size: Option<u64>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
}

pub(crate) use lianyin_share::structs::external_source::ExternalSourceError;

pub(crate) const REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

pub(crate) fn client() -> Result<reqwest::Client, ExternalSourceError> {
    // Clones share reqwest's connection pool; authentication stays per request.
    static CLIENT: std::sync::LazyLock<Result<reqwest::Client, ()>> = std::sync::LazyLock::new(|| {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(std::time::Duration::from_secs(10))
            .read_timeout(REQUEST_TIMEOUT)
            .build()
            .map_err(|_| ())
    });
    CLIENT.as_ref().cloned().map_err(|_| ExternalSourceError::Transport)
}

/// Preserve actionable transport categories without retaining a credential-bearing URL.
pub(crate) fn transport_error(error: reqwest::Error) -> ExternalSourceError {
    use std::error::Error;
    let failure = if error.is_timeout() {
        ExternalSourceError::Timeout
    } else if error.is_connect() {
        ExternalSourceError::Connection
    } else {
        ExternalSourceError::Transport
    };
    let mut cause = error.source();
    let mut io_kind = None;
    while let Some(source) = cause {
        if let Some(io) = source.downcast_ref::<std::io::Error>() {
            io_kind = Some(io.kind());
            break;
        }
        cause = source.source();
    }
    tracing::warn!(%failure, ?io_kind, "External source transport failed");
    failure
}

/// A connection or resolved scope URL may already be percent-encoded. Its
/// runtime use is not subject to the user-entered connection text budget.
pub(crate) fn base_url(connection: &ExternalSourceConnection) -> Result<url::Url, ExternalSourceError> {
    let mut url = url::Url::parse(connection.server_url.trim()).map_err(|_| ExternalSourceError::InvalidAddress)?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(ExternalSourceError::InvalidAddress);
    }
    if !url.path().ends_with('/') {
        url.set_path(&format!("{}/", url.path()));
    }
    Ok(url)
}

pub(crate) fn check_status(status: reqwest::StatusCode) -> Result<(), ExternalSourceError> {
    match status.as_u16() {
        401 => Err(ExternalSourceError::Authentication),
        403 => Err(ExternalSourceError::Forbidden),
        404 | 410 => Err(ExternalSourceError::Missing),
        412 => Err(ExternalSourceError::VersionChanged),
        200..=299 => Ok(()),
        _ => Err(ExternalSourceError::HttpStatus(status.as_u16())),
    }
}

#[cfg(test)]
pub(crate) mod tests;
