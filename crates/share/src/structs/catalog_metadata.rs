//! Catalog descriptions and review groups, separate from private resource locations.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Result as JsonResult, Value};

use super::{
    library::LibraryId,
    music::{Music, MusicDetail, MusicId, MusicMeta},
    music_list::MusicListId,
    zone_control::ZoneTarget,
};

/// Keep these serialized keys compatible with metadata maintenance policies.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MetadataGroup {
    Title,
    Artist,
    Release,
    Covers,
    Genre,
    Credits,
    Language,
    Comment,
    Aliases,
    ExtraTags,
    Bpm,
    Isrc,
    Publisher,
    Copyright,
}

impl MetadataGroup {
    pub fn key(self) -> &'static str {
        match self {
            Self::Title => "title",
            Self::Artist => "artist",
            Self::Release => "release",
            Self::Covers => "covers",
            Self::Genre => "genre",
            Self::Credits => "credits",
            Self::Language => "language",
            Self::Comment => "comment",
            Self::Aliases => "aliases",
            Self::ExtraTags => "extra_tags",
            Self::Bpm => "bpm",
            Self::Isrc => "isrc",
            Self::Publisher => "publisher",
            Self::Copyright => "copyright",
        }
    }

    pub const ALL: [Self; 14] = [
        Self::Title,
        Self::Artist,
        Self::Release,
        Self::Covers,
        Self::Genre,
        Self::Credits,
        Self::Language,
        Self::Comment,
        Self::Aliases,
        Self::ExtraTags,
        Self::Bpm,
        Self::Isrc,
        Self::Publisher,
        Self::Copyright,
    ];
}

/// Public description only; private paths, membership and listening history are
/// deliberately absent. Resource facts in the summary do not confer overwrite rights.
#[derive(Clone, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogMetadata {
    pub meta: MusicMeta,
    pub detail: MusicDetail,
}

impl From<&Music> for CatalogMetadata {
    fn from(music: &Music) -> Self {
        Self {
            meta: music.meta.clone(),
            detail: music.detail.clone(),
        }
    }
}

/// A local adoption target. Remote IDs never double as local operation keys.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CatalogUpdateTarget {
    Library(LibraryId),
    Musiclist(MusicListId),
    /// Metadata adoption on the Zone host, independent of library subscriptions.
    ZoneExact {
        target: ZoneTarget,
        source_endpoint_id: crate::EndpointId,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogGroupDifference {
    pub group: MetadataGroup,
    pub protected: bool,
}

/// One actual remote response compared with the current adopted description.
/// The operation owns this bounded preview; it is never a durable conflict box.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogMetadataDifference {
    pub music_id: MusicId,
    pub remote_music_id: MusicId,
    pub current: CatalogMetadata,
    pub incoming: CatalogMetadata,
    pub known_empty_groups: Vec<MetadataGroup>,
    pub groups: Vec<CatalogGroupDifference>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogGroupChoice {
    pub remote_music_id: MusicId,
    pub group: MetadataGroup,
    pub accept: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CatalogUpdateDecision {
    Groups(Vec<CatalogGroupChoice>),
    AcceptRemaining,
    KeepRemaining,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum CatalogUpdatePhase {
    #[default]
    Fetching,
    Reviewing,
    Finished,
    Aborted,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogUpdateCounts {
    pub obtained: usize,
    pub accepted_groups: usize,
    pub kept_groups: usize,
    pub protected_groups: usize,
    pub failed: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CatalogUpdateFailure {
    SourceUnavailable,
    SourceChanged,
    FetchFailed,
    PublishFailed,
    Cancelled,
}

/// Bounded presentation of failed work; execution IDs and cursors stay backend-owned.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CatalogUpdateFailedScopeKind {
    Children,
    Pages,
    Details,
    WholeTarget,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogUpdateFailedScope {
    pub kind: CatalogUpdateFailedScopeKind,
    pub display_name: String,
    pub count: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CatalogUpdateSource {
    Peer { endpoint_id: String },
    External { library_id: LibraryId },
}

/// Complete, correlated operation projection shared by Invoke and Emit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogUpdateView {
    pub operation_id: String,
    pub request_id: String,
    pub target: CatalogUpdateTarget,
    pub display_name: String,
    pub source: CatalogUpdateSource,
    pub revision: u64,
    pub phase: CatalogUpdatePhase,
    pub counts: CatalogUpdateCounts,
    pub enumeration_complete: bool,
    pub failure: Option<CatalogUpdateFailure>,
    pub differences: Vec<CatalogMetadataDifference>,
    pub failed_scopes: Vec<CatalogUpdateFailedScope>,
}

impl CatalogMetadata {
    pub fn group_value(&self, group: MetadataGroup) -> JsonResult<Value> {
        let metadata = self;
        macro_rules! value {
        ($($part:ident.$field:ident),+ $(,)?) => {
            serde_json::to_value(($(&metadata.$part.$field,)+))
        };
    }
        match group {
            MetadataGroup::Title => value!(meta.title),
            MetadataGroup::Artist => value!(meta.artist, meta.artists, meta.artist_credit),
            MetadataGroup::Release => value!(
                meta.album,
                meta.album_artist,
                meta.track_number,
                meta.disc_number,
                meta.year,
                meta.release
            ),
            MetadataGroup::Covers => value!(meta.cover_hash, meta.album_cover_hash),
            MetadataGroup::Genre => value!(meta.genre),
            MetadataGroup::Credits => value!(detail.composer, detail.lyricist),
            MetadataGroup::Language => value!(detail.language, detail.guess_language),
            MetadataGroup::Comment => value!(detail.comment),
            MetadataGroup::Aliases => value!(detail.alias),
            MetadataGroup::ExtraTags => {
                // HashMap insertion order must not change an input decision stamp.
                let tags: BTreeMap<_, _> = metadata.detail.extra_tags.iter().collect();
                Ok(serde_json::to_value((tags,))?)
            }
            MetadataGroup::Bpm => value!(detail.bpm),
            MetadataGroup::Isrc => value!(detail.isrc),
            MetadataGroup::Publisher => value!(detail.publisher),
            MetadataGroup::Copyright => value!(detail.copyright),
        }
    }
}
