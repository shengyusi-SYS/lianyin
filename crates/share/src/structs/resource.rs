//! Stable catalog references, exact file identity and physical locations are separate.

use std::fmt::{Display, Formatter};

use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ToSql, ToSqlOutput, ValueRef};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

use super::library::LibraryId;
use super::music::{CatalogIdentifier, CatalogIdentifierKind, MusicId};

#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum FileContentKeyError {
    #[error("unsupported file digest algorithm")]
    UnsupportedAlgorithm,
    #[error("a BLAKE3 file digest must contain 64 hexadecimal characters")]
    InvalidDigest,
}

/// A complete-file digest. Construction does not imply this device read the file.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "FileContentKeyWire", into = "FileContentKeyWire")]
pub struct FileContentKey {
    digest: String,
}

#[derive(Serialize, Deserialize)]
struct FileContentKeyWire {
    algorithm: String,
    digest: String,
}

impl FileContentKey {
    pub const ALGORITHM: &str = "blake3";

    pub fn from_blake3_hex(digest: &str) -> Result<Self, FileContentKeyError> {
        if digest.len() != 64 || !digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(FileContentKeyError::InvalidDigest);
        }
        Ok(Self {
            digest: digest.to_ascii_lowercase(),
        })
    }

    pub fn digest(&self) -> &str {
        &self.digest
    }
}

impl TryFrom<FileContentKeyWire> for FileContentKey {
    type Error = FileContentKeyError;

    fn try_from(value: FileContentKeyWire) -> Result<Self, Self::Error> {
        if value.algorithm != Self::ALGORITHM {
            return Err(FileContentKeyError::UnsupportedAlgorithm);
        }
        Self::from_blake3_hex(&value.digest)
    }
}

impl From<FileContentKey> for FileContentKeyWire {
    fn from(value: FileContentKey) -> Self {
        Self {
            algorithm: FileContentKey::ALGORITHM.to_owned(),
            digest: value.digest,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ResourceInstanceId(Uuid);

impl ResourceInstanceId {
    pub fn new() -> Self {
        Self(Uuid::now_v7())
    }
}

impl Default for ResourceInstanceId {
    fn default() -> Self {
        Self::new()
    }
}

impl Display for ResourceInstanceId {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl ToSql for ResourceInstanceId {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(ToSqlOutput::from(self.to_string()))
    }
}

impl FromSql for ResourceInstanceId {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        Uuid::parse_str(value.as_str()?)
            .map(Self)
            .map_err(|error| FromSqlError::Other(Box::new(error)))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ResourceFileVersion {
    pub size: u64,
    /// Unknown when importing legacy observations; never invent nanosecond precision.
    pub modified_ns: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceObservation {
    pub instance_id: ResourceInstanceId,
    pub revision: u64,
    pub file_version: ResourceFileVersion,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ResourceLocator {
    External {
        library_id: LibraryId,
        instance_id: ResourceInstanceId,
    },
    LocalFile {
        path: String,
    },
    PeerMusic {
        endpoint_id: String,
        music_id: MusicId,
    },
}

/// The actual selected representation, never a background work claim revision.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceReadVersion {
    LocalFile(ResourceFileVersion),
    External { revision: u64 },
}

/// A read is scoped by its existing catalog target. These optional facts narrow
/// the selection without exposing a path or pinning a background work revision.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceReadConstraint {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<ResourceReadVersion>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<ResourceInstanceId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_key: Option<FileContentKey>,
}

pub const RESOURCE_READ_HEADER: &str = "x-lianyin-resource";
/// Evidence about the selected file. Never part of its version or read authority.
pub const FILE_DERIVATION_HEADER: &str = "x-lianyin-file-derivation";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FileDerivation {
    pub lossy_source: Option<bool>,
    pub upscaled: Option<bool>,
}

impl FileDerivation {
    /// Positive evidence survives copies, including legacy or incomplete observations.
    pub fn merged(self, other: Self) -> Self {
        Self {
            lossy_source: self.lossy_source.max(other.lossy_source),
            upscaled: self.upscaled.max(other.upscaled),
        }
    }

    pub fn is_lossy_upscale(self) -> bool {
        self.lossy_source == Some(true) && self.upscaled == Some(true)
    }
}

impl ResourceReadConstraint {
    /// A catalog revision, an instance ID or a file length alone cannot identify
    /// bytes across requests. HTTP origins may additionally pin a strong ETag.
    pub fn pins_file_bytes(&self, length: u64) -> bool {
        match self.version {
            Some(ResourceReadVersion::LocalFile(file)) => {
                file.size == length
                    && (self.content_key.is_some()
                        || (self.instance_id.is_some() && file.modified_ns.is_some_and(|time| time != 0)))
            }
            _ => self.content_key.is_some(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.instance_id.is_none() && self.content_key.is_none() && self.version.is_none()
    }

    /// A successful peer response must provide every fact the caller selected.
    pub fn accepts(&self, actual: &Self) -> bool {
        self.instance_id.is_none_or(|id| actual.instance_id == Some(id))
            && self.version.is_none_or(|version| actual.version == Some(version))
            && self
                .content_key
                .as_ref()
                .is_none_or(|key| actual.content_key.as_ref() == Some(key))
    }

    /// A consumer may narrow a grant, never replace its already selected facts.
    pub fn intersect(&self, requested: &Self) -> Option<Self> {
        if self.instance_id.zip(requested.instance_id).is_some_and(|(a, b)| a != b)
            || self.version.zip(requested.version).is_some_and(|(a, b)| a != b)
            || self
                .content_key
                .as_ref()
                .zip(requested.content_key.as_ref())
                .is_some_and(|(a, b)| a != b)
        {
            return None;
        }
        Some(Self {
            version: self.version.or(requested.version),
            instance_id: self.instance_id.or(requested.instance_id),
            content_key: self.content_key.clone().or_else(|| requested.content_key.clone()),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceRetention {
    Managed,
    Cache,
    Solidified,
    Downloaded,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceReadCandidate {
    pub music_id: MusicId,
    pub locator: ResourceLocator,
    /// A remote catalog locator need not identify a physical instance.
    pub observation: Option<ResourceObservation>,
    /// Selected external instance revision; external size may be unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_revision: Option<u64>,
    /// This candidate's saved evidence; an unknown locator stays unknown.
    pub content_key: Option<FileContentKey>,
    /// Exact identity required by the requested catalog, independent of the
    /// locator's evidence. Legacy metadata routes cannot inherit a target key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_content_key: Option<FileContentKey>,
    pub library_id: Option<LibraryId>,
    pub retention: Option<ResourceRetention>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MusicIdentityRedirect {
    pub previous_id: MusicId,
    pub effective_id: MusicId,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResourceContentConfirmation {
    Confirmed {
        music_id: MusicId,
        redirects: Vec<MusicIdentityRedirect>,
    },
    StaleObservation,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resource_continuity_source_ids_supplement_tags_and_reject_recording_conflicts() {
        let mut previous = ResourceSourceBasis {
            title: "Old spelling".into(),
            artist: "Artist".into(),
            format: "flac".into(),
            ..Default::default()
        };
        previous.identifiers.push(CatalogIdentifier {
            kind: CatalogIdentifierKind::Recording,
            authority: "musicbrainz".into(),
            value: "recording-a".into(),
        });
        let mut current = previous.clone();
        current.title = "Corrected spelling".into();
        assert!(previous.matches_move(&current));
        current.identifiers[0].value = "recording-b".into();
        assert!(!previous.matches_move(&current));
        assert!(previous.incompatible_with(&current));
        current.identifiers[0].value = "recording-a".into();
        current.format = "mp3".into();
        assert!(
            !previous.matches_move(&current),
            "a shared recording is not the same encoding"
        );
    }

    #[test]
    fn resource_continuity_legacy_basis_uses_normalized_tags_without_inventing_ids() {
        let previous: ResourceSourceBasis =
            serde_json::from_str(r#"{"title":" Song ","artist":"ARTIST","album":"Album","track_number":2}"#).unwrap();
        assert!(previous.identifiers.is_empty());
        let mut current = previous.clone();
        current.title = "song".into();
        current.artist = "artist".into();
        assert!(previous.matches_move(&current));
        current.track_number = 3;
        assert!(!previous.matches_move(&current));
        assert!(!ResourceSourceBasis::default().matches_move(&ResourceSourceBasis::default()));
    }

    #[test]
    fn file_content_key_wire_preserves_algorithm_and_normalizes_hex() {
        // The official BLAKE3 empty-input digest, independent of the implementation.
        let digest = "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262";
        let input = serde_json::json!({"algorithm": "blake3", "digest": digest.to_uppercase()});
        let key: FileContentKey = serde_json::from_value(input).unwrap();
        assert_eq!(key.digest(), digest);
        assert_eq!(
            serde_json::to_value(key).unwrap(),
            serde_json::json!({"algorithm": "blake3", "digest": digest})
        );
    }

    #[test]
    fn file_content_key_rejects_legacy_and_partial_digests() {
        for digest in ["", "d41d8cd98f00b204e9800998ecf8427e", &"z".repeat(64)] {
            assert_eq!(
                FileContentKey::from_blake3_hex(digest),
                Err(FileContentKeyError::InvalidDigest)
            );
        }
        assert!(
            serde_json::from_value::<FileContentKey>(serde_json::json!({
                "algorithm": "sha256", "digest": "0".repeat(64)
            }))
            .is_err()
        );
    }
}

/// A publisher's original entry. Forwarding never turns the forwarder into its author.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogEntryOrigin {
    pub issuer: String,
    pub entry: MusicId,
    pub revision: u64,
}

/// Observed source tags and already obtained technical properties, never user edits.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ResourceSourceBasis {
    /// Raw publisher and entry. Forwarded copies keep this pair and revision.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<CatalogEntryOrigin>,
    pub album_artist: String,
    pub edition: String,
    pub release_date: String,
    pub original_date: String,
    pub disc_total: Option<u32>,
    pub track_total: Option<u32>,
    pub isrc: String,
    pub second_precision: bool,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub track_number: u32,
    pub disc_number: u32,
    pub format: String,
    pub codec: String,
    pub duration_ms: u32,
    pub sample_rate: u32,
    pub bits_per_sample: u32,
    pub bitrate: u32,
    pub identifiers: Vec<CatalogIdentifier>,
}

/// Source-local lookup hints, never catalog IDs or complete byte identities.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ResourceMoveKey {
    ReleaseTrack(String, String),
    Recording(String, String),
    Tags(String, String, String, u32, u32),
}

impl ResourceSourceBasis {
    pub fn from_music(music: &super::music::Music) -> Self {
        Self {
            format: music.detail.format.to_ascii_lowercase(),
            codec: music.detail.codec.clone(),
            bits_per_sample: music.detail.bits_per_sample,
            bitrate: music.detail.bitrate,
            sample_rate: music.detail.sample_rate,
            isrc: music.detail.isrc.clone(),
            ..Self::from_meta(&music.meta)
        }
    }

    pub fn from_meta(meta: &super::music::MusicMeta) -> Self {
        let release = &meta.release;
        let credit = if !meta.album_artist.trim().is_empty() {
            meta.album_artist.clone()
        } else if !release.credit.display.trim().is_empty() {
            release.credit.display.clone()
        } else {
            release
                .credit
                .members
                .iter()
                .map(|m| m.name.as_str())
                .collect::<Vec<_>>()
                .join("; ")
        };
        Self {
            title: meta.title.clone(),
            artist: meta.artist.clone(),
            album: meta.album.clone(),
            album_artist: credit,
            edition: release.version.clone(),
            release_date: if release.release_date.is_empty() && meta.year > 0 {
                meta.year.to_string()
            } else {
                release.release_date.clone()
            },
            original_date: release.original_date.clone(),
            disc_total: release.disc_total,
            track_total: release.track_total,
            track_number: meta.track_number,
            disc_number: meta.disc_number,
            duration_ms: meta.duration_ms,
            identifiers: release
                .identifiers
                .iter()
                .filter(|id| {
                    matches!(
                        id.kind,
                        CatalogIdentifierKind::Recording
                            | CatalogIdentifierKind::ReleaseTrack
                            | CatalogIdentifierKind::Release
                    )
                })
                .cloned()
                .collect(),
            ..Default::default()
        }
    }

    pub fn move_keys(&self) -> Vec<ResourceMoveKey> {
        let mut keys = Vec::new();
        for id in &self.identifiers {
            let authority = id.authority.trim().to_ascii_lowercase();
            let value = if authority == "musicbrainz" {
                id.value.trim().to_ascii_lowercase()
            } else {
                id.value.trim().to_owned()
            };
            if authority.is_empty() || value.is_empty() {
                continue;
            }
            let key = match id.kind {
                CatalogIdentifierKind::ReleaseTrack => ResourceMoveKey::ReleaseTrack(authority, value),
                CatalogIdentifierKind::Recording => ResourceMoveKey::Recording(authority, value),
                _ => continue,
            };
            if !keys.contains(&key) {
                keys.push(key);
            }
        }
        let title = self.title.trim().to_lowercase();
        let artist = self.artist.trim().to_lowercase();
        if !title.is_empty() && !artist.is_empty() {
            keys.push(ResourceMoveKey::Tags(
                title,
                artist,
                self.album.trim().to_lowercase(),
                self.track_number,
                self.disc_number,
            ));
        }
        keys
    }

    fn recording_conflicts(&self, next: &Self) -> bool {
        let a = self.move_keys();
        let b = next.move_keys();
        a.iter().any(|left| {
            let ResourceMoveKey::Recording(authority, _) = left else {
                return false;
            };
            let same_authority: Vec<_> = b
                .iter()
                .filter(|key| matches!(key, ResourceMoveKey::Recording(other, _) if other == authority))
                .collect();
            !same_authority.is_empty() && !same_authority.iter().any(|key| a.contains(key))
        })
    }

    pub fn incompatible_with(&self, next: &Self) -> bool {
        (!self.format.is_empty() && !next.format.is_empty() && self.format != next.format)
            || (self.sample_rate != 0 && next.sample_rate != 0 && self.sample_rate != next.sample_rate)
            || (self.duration_ms != 0
                && next.duration_ms != 0
                && self.duration_ms.abs_diff(next.duration_ms) > 2000.max(self.duration_ms / 50))
            || self.recording_conflicts(next)
    }

    /// Stronger shared hints win; tags can disambiguate files sharing a recording.
    pub fn move_match_score(&self, next: &Self) -> u8 {
        if self.incompatible_with(next) {
            return 0;
        }
        let next = next.move_keys();
        self.move_keys()
            .iter()
            .filter(|key| next.contains(key))
            .fold(0, |score, key| {
                score
                    | match key {
                        ResourceMoveKey::ReleaseTrack(..) => 4,
                        ResourceMoveKey::Recording(..) => 2,
                        ResourceMoveKey::Tags(..) => 1,
                    }
            })
    }

    pub fn matches_move(&self, next: &Self) -> bool {
        self.move_match_score(next) != 0
    }
}

/// One directly managed scope. Forwarders preserve the issuer, scope and revision.
/// A missing declaration is unknown, never an assertion of zero copies.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectResourceFact {
    pub issuer: String,
    pub scope: MusicId,
    pub revision: u64,
    pub permanent_count: u64,
    pub single: Option<DirectResourceInstance>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectResourceInstance {
    pub instance_id: ResourceInstanceId,
    pub revision: u64,
    pub content_key: Option<FileContentKey>,
    pub source_basis: Option<ResourceSourceBasis>,
}
