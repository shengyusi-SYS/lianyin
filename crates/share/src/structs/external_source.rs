//! Local connection inputs. Secrets never appear in public library projections.
use super::{catalog_metadata::CatalogUpdateView, library::LibraryId};
use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalSourceKind {
    Navidrome,
    WebDav,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalLibrarySummary {
    pub kind: ExternalSourceKind,
    pub auto_update: bool,
    /// Local saved connection identity; omitted from remote library projections.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_id: Option<String>,
}

/// Only accepted by local Invoke; never included in library/P2P responses.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalSourceConnection {
    pub kind: ExternalSourceKind,
    pub server_url: String,
    pub username: String,
    pub password: String,
    pub music_folder_id: Option<String>,
}
impl fmt::Debug for ExternalSourceConnection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExternalSourceConnection")
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ExternalSourceScope {
    pub id: String,
    pub name: String,
}

/// A reusable local connection. Authentication is deliberately absent.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ExternalSourceSummary {
    pub id: String,
    pub name: String,
    pub kind: ExternalSourceKind,
    pub server_url: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ExternalLibraryScope {
    WebDav { path: String },
    Navidrome { music_folder_id: Option<String> },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SaveExternalSourceInvoke {
    pub name: String,
    pub connection: ExternalSourceConnection,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BrowseExternalSourceInvoke {
    pub source_id: String,
    pub path: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BrowseExternalSourceReturn {
    /// Active bindings on this connection. Empty ID denotes all Navidrome folders.
    #[serde(default)]
    pub bound_scope_ids: std::collections::BTreeSet<String>,
    pub current_path: String,
    pub parent_path: Option<String>,
    pub entries: Vec<ExternalSourceScope>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RemoveExternalSourceInvoke {
    pub source_id: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CheckExternalSourceInvoke {
    pub connection: ExternalSourceConnection,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CheckExternalSourceReturn {
    pub scopes: Vec<ExternalSourceScope>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AddExternalLibraryInvoke {
    pub name: String,
    pub source_id: String,
    pub scope: ExternalLibraryScope,
    pub auto_update: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AddExternalLibraryReturn {
    pub library_id: LibraryId,
    pub update: Option<CatalogUpdateView>,
    pub update_start_failed: bool,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct UpdateExternalLibraryAuthInvoke {
    pub library_id: LibraryId,
    pub password: String,
}
impl fmt::Debug for UpdateExternalLibraryAuthInvoke {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UpdateExternalLibraryAuthInvoke")
            .field("library_id", &self.library_id)
            .finish_non_exhaustive()
    }
}

/// Update the saved connection, including when no library is bound yet.
/// Every library using this source uses the same verified password.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateExternalSourceAuthInvoke {
    pub source_id: String,
    pub password: String,
}

impl fmt::Debug for UpdateExternalSourceAuthInvoke {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UpdateExternalSourceAuthInvoke")
            .field("source_id", &self.source_id)
            .finish_non_exhaustive()
    }
}

/// Safe local Invoke failures; no URL, credentials or server-provided text.
/// The existing in-process anyhow channel preserves this type for UI localization.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum ExternalSourceError {
    #[error("external source authentication was rejected")]
    Authentication,
    #[error("external source denied access")]
    Forbidden,
    #[error("external resource is unavailable")]
    Unavailable,
    #[error("external resource was explicitly reported missing")]
    Missing,
    #[error("external source does not support original byte range reads")]
    UnsupportedRange,
    #[error("external resource changed; reload it before reading")]
    VersionChanged,
    #[error("external source returned an invalid protocol response")]
    Protocol,
    #[error("external source request failed")]
    Transport,
    #[error("external source request timed out")]
    Timeout,
    #[error("could not establish an external source connection")]
    Connection,
    #[error("external source returned HTTP {0}")]
    HttpStatus(u16),
    #[error("invalid external source address or scope")]
    InvalidAddress,
    #[error("external source is still used by a music library")]
    InUse,
}
