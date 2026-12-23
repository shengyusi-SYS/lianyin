use std::collections::HashMap;
use std::fmt::{Display, Formatter};
use std::ops::Deref;
use std::str::FromStr;

use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ToSql, ToSqlOutput, ValueRef};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::structs::library::LibraryId;
use crate::structs::sharing::MusicOrigin;

/// 刮削状态：标识音乐元数据的完成度
///
/// 仅作为 SQL 独立列存储，不序列化到 MusicPrivate JSON 中。
/// 通过 `#[serde(skip)]` 在 MusicPrivate 中声明运行时字段。
#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub enum ScrapeStatus {
    #[default]
    Pending,
    HighPriority,
    InProgress,
    Completed,
    Failed(String), // reason 仅用于 tracing 日志，不存 DB
}

impl ScrapeStatus {
    pub fn to_sql_str(&self) -> &str {
        match self {
            Self::Pending => "pending",
            Self::HighPriority => "high_priority",
            Self::InProgress => "in_progress",
            Self::Completed => "completed",
            Self::Failed(_) => "failed",
        }
    }

    pub fn from_sql_str(s: &str) -> Self {
        match s {
            "pending" => Self::Pending,
            "high_priority" => Self::HighPriority,
            "in_progress" => Self::InProgress,
            "completed" => Self::Completed,
            "failed" => Self::Failed(String::new()),
            _ => Self::Pending,
        }
    }
}

#[derive(Clone, Eq, PartialEq, Ord, PartialOrd, Hash, Debug, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct MusicId(String);

impl MusicId {
    pub fn new() -> Self {
        Self(Uuid::now_v7().to_string())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn as_uuid(&self) -> Uuid {
        Uuid::parse_str(&self.0).expect("MusicId must always contain a valid UUID")
    }
}

impl Default for MusicId {
    fn default() -> Self {
        Self(Uuid::nil().to_string())
    }
}

impl Deref for MusicId {
    type Target = str;

    fn deref(&self) -> &Self::Target {
        self.as_str()
    }
}

impl AsRef<str> for MusicId {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl Display for MusicId {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<Uuid> for MusicId {
    fn from(value: Uuid) -> Self {
        Self(value.to_string())
    }
}

impl From<MusicId> for Uuid {
    fn from(value: MusicId) -> Self {
        value.as_uuid()
    }
}

impl From<MusicId> for String {
    fn from(value: MusicId) -> Self {
        value.0
    }
}

impl FromStr for MusicId {
    type Err = uuid::Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(Self(Uuid::parse_str(s)?.to_string()))
    }
}

impl TryFrom<String> for MusicId {
    type Error = uuid::Error;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::from_str(&value)
    }
}

impl TryFrom<&str> for MusicId {
    type Error = uuid::Error;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        Self::from_str(value)
    }
}

impl ToSql for MusicId {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(ToSqlOutput::from(self.as_str().to_owned()))
    }
}

impl FromSql for MusicId {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        let value = value.as_str()?;
        Self::from_str(value).map_err(|err| FromSqlError::Other(Box::new(err)))
    }
}

#[derive(Clone, Eq, PartialEq, Ord, PartialOrd, Hash, Debug, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct MusicListEntryId(String);

impl MusicListEntryId {
    pub fn new() -> Self {
        Self(Uuid::now_v7().to_string())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn as_uuid(&self) -> Uuid {
        Uuid::parse_str(&self.0).expect("MusicListEntryId must always contain a valid UUID")
    }
}

impl Default for MusicListEntryId {
    fn default() -> Self {
        Self(Uuid::nil().to_string())
    }
}

impl Deref for MusicListEntryId {
    type Target = str;

    fn deref(&self) -> &Self::Target {
        self.as_str()
    }
}

impl AsRef<str> for MusicListEntryId {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl Display for MusicListEntryId {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<Uuid> for MusicListEntryId {
    fn from(value: Uuid) -> Self {
        Self(value.to_string())
    }
}

impl From<MusicListEntryId> for Uuid {
    fn from(value: MusicListEntryId) -> Self {
        value.as_uuid()
    }
}

impl From<MusicListEntryId> for String {
    fn from(value: MusicListEntryId) -> Self {
        value.0
    }
}

impl FromStr for MusicListEntryId {
    type Err = uuid::Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(Self(Uuid::parse_str(s)?.to_string()))
    }
}

impl TryFrom<String> for MusicListEntryId {
    type Error = uuid::Error;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::from_str(&value)
    }
}

impl TryFrom<&str> for MusicListEntryId {
    type Error = uuid::Error;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        Self::from_str(value)
    }
}

impl ToSql for MusicListEntryId {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(ToSqlOutput::from(self.as_str().to_owned()))
    }
}

impl FromSql for MusicListEntryId {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        let value = value.as_str()?;
        Self::from_str(value).map_err(|err| FromSqlError::Other(Box::new(err)))
    }
}

pub type MusicHash = String;
pub type CoverHash = String;

/// Typed evidence is independent of local catalog IDs and resource identity.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CatalogIdentifierKind {
    Artist,
    Release,
    ReleaseGroup,
    Recording,
    ReleaseTrack,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogIdentifier {
    pub kind: CatalogIdentifierKind,
    pub authority: String,
    pub value: String,
}

#[derive(Clone, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ArtistCreditMember {
    pub name: String,
    pub sort_name: String,
    pub join_phrase: String,
    pub identifiers: Vec<CatalogIdentifier>,
}

#[derive(Clone, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ArtistCredit {
    pub display: String,
    pub members: Vec<ArtistCreditMember>,
    /// Retained without positional assignment when counts do not match.
    pub unassigned_identifiers: Vec<CatalogIdentifier>,
}

#[derive(Clone, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReleaseEvidence {
    pub credit: ArtistCredit,
    pub identifiers: Vec<CatalogIdentifier>,
    pub version: String,
    /// Source precision is retained: year, year-month or full date.
    pub release_date: String,
    pub original_date: String,
    pub track_total: Option<u32>,
    pub disc_total: Option<u32>,
}

/// 列表视图数据（热路径，从结构化列直读，零 JSON 反序列化）
/// A local selection retains an original member. The membership stamp guards
/// a write made from an older view, and is not part of a saved entry.
#[derive(Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub struct TrackSelection {
    pub member_id: i64,
    pub members: String,
}

/// One item in a captured local playback window. Only an approved
/// publisher origin, never this local member, is sent to another host.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CatalogTrackRef {
    pub music_id: MusicId,
    #[serde(skip)]
    pub member_id: Option<i64>,
}

impl From<MusicId> for CatalogTrackRef {
    fn from(music_id: MusicId) -> Self {
        Self {
            music_id,
            member_id: None,
        }
    }
}

impl From<&MusicMeta> for CatalogTrackRef {
    fn from(meta: &MusicMeta) -> Self {
        Self {
            music_id: meta.id.clone(),
            member_id: meta.selection.as_ref().map(|s| s.member_id),
        }
    }
}

#[derive(Clone, Default, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub struct MusicMeta {
    /// This device's handle. Shared responses use publisher evidence only.
    #[serde(skip)]
    pub selection: Option<TrackSelection>,
    /// Original entries within this response's authorized scope. None indicates
    /// an older publisher, Some(empty) deliberately grants no entry evidence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position_sources: Option<Vec<super::resource::ResourceSourceBasis>>,
    /// Resource-owner facts accompany bounded remote responses; adoption ignores them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resource_facts: Vec<super::resource::DirectResourceFact>,
    /// Current owner corrections for a previous scope; not copies of this catalog.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resource_scope_updates: Vec<super::resource::DirectResourceFact>,
    pub id: MusicId,
    pub hash: MusicHash,
    /// Complete byte identity, when known. In an explicit remote summary this
    /// qualifies the requested locator, not a legacy metadata redirect target.
    #[serde(default)]
    pub content_key: Option<super::resource::FileContentKey>,
    pub cover_hash: CoverHash,
    #[serde(default)]
    pub album_cover_hash: CoverHash,
    pub title: String,
    pub artist: String, // TPE1 主艺术家（排序/索引用）
    #[serde(default)]
    pub artists: Vec<String>, // 完整艺术家列表
    #[serde(default)]
    pub artist_credit: ArtistCredit,
    #[serde(default)]
    pub release: ReleaseEvidence,
    pub album: String,
    #[serde(default)]
    pub album_artist: String, // TPE2
    pub quality: String,
    pub size: u64,
    pub duration_ms: u32, // 时长（毫秒）
    pub source: String,
    #[serde(default)]
    pub track_number: u32, // TRCK
    #[serde(default)]
    pub disc_number: u32, // TPOS（标准: disc，非 disk）
    #[serde(default)]
    pub year: u16, // 0 = 未知
    #[serde(default)]
    pub genre: String,
    #[serde(default)]
    pub artist_letter: String, // 首字母分组排序
    /// 来源类型："Local" / "Remote"（music 表现有列，用于前端灰显判断）
    #[serde(default)]
    pub origin_type: String,
    /// 文件所属端提供的纯文件名（含扩展名）；未知时为空。
    #[serde(default)]
    pub file_name: String,
}

impl MusicMeta {
    /// Replace release and credit fields only. Technical properties belong to the actual file.
    pub fn apply_edition(&mut self, basis: &super::resource::ResourceSourceBasis) {
        self.artist_credit = Default::default();
        self.release.credit = Default::default();
        self.title.clone_from(&basis.title);
        self.artist.clone_from(&basis.artist);
        self.artists.clear();
        if !basis.artist.is_empty() {
            self.artists.push(basis.artist.clone());
        }
        self.artist_letter = basis
            .artist
            .chars()
            .next()
            .map(|c| c.to_uppercase().to_string())
            .unwrap_or_default();
        self.album.clone_from(&basis.album);
        self.album_artist.clone_from(&basis.album_artist);
        self.track_number = basis.track_number;
        self.disc_number = basis.disc_number;
        self.release.version.clone_from(&basis.edition);
        self.release.release_date.clone_from(&basis.release_date);
        self.release.original_date.clone_from(&basis.original_date);
        self.release.identifiers.clone_from(&basis.identifiers);
        self.release.track_total = basis.track_total;
        self.release.disc_total = basis.disc_total;
    }

    /// Carry original tags only for entries included in this outgoing scope.
    /// Keep the existing continuity revisions and counts even on a withdrawal.
    pub fn set_shared_position_sources(&mut self, sources: Vec<super::resource::ResourceSourceBasis>) {
        for fact in self.resource_facts.iter_mut().chain(&mut self.resource_scope_updates) {
            let Some(file) = fact.single.as_mut() else { continue };
            if file.source_basis.is_some() {
                file.source_basis = sources
                    .iter()
                    .find(|s| {
                        s.origin
                            .as_ref()
                            .is_some_and(|o| o.issuer == fact.issuer && o.entry == fact.scope)
                    })
                    .cloned()
                    .map(|mut s| {
                        s.origin = None;
                        s
                    });
            }
        }
        self.position_sources = Some(sources);
    }
}

/// 详情页数据（冷路径，按需从 detail JSON 反序列化）
#[derive(Clone, Default, Eq, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct MusicDetail {
    /// Decoded stream codec, independent of the file/container extension.
    pub codec: String,
    pub bits_per_sample: u32,
    pub format: String,   // "mp3", "flac", "aac"
    pub sample_rate: u32, // Hz
    pub bitrate: u32,     // kbps
    pub composer: String, // TCOM
    pub lyricist: String, // TEXT/Writer
    pub language: String, // TLAN
    pub guess_language: String,
    pub comment: String,    // COMM
    pub alias: Vec<String>, // 别名/译名
    pub extra_tags: HashMap<String, String>,
    pub bpm: Option<u32>,  // TBPM
    pub isrc: String,      // TSRC
    pub publisher: String, // TPUB
    pub copyright: String, // TCOP
}

/// 本地管理数据
#[derive(Clone, Default, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub struct MusicPrivate {
    pub local_path: String,
    pub library_id: Option<LibraryId>,
    pub play_progress: u64, // 播放进度（ms）
    pub play_count: u32,
    #[serde(default)]
    pub origin: MusicOrigin,
    #[serde(default)]
    pub last_modified: u64,
    #[serde(skip)]
    pub scrape_status: ScrapeStatus,
    #[serde(skip)]
    pub canonical_id: Option<String>,
}

/// 完整音乐对象（仅在需要全部信息时构建）
#[derive(Clone, Default, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub struct Music {
    pub meta: MusicMeta,
    pub detail: MusicDetail,
    pub private: MusicPrivate,
}

impl Music {
    /// 清除隐私字段，用于 P2P 共享响应
    pub fn strip_private(&mut self) {
        self.private.local_path = String::new();
        self.private.library_id = None;
        self.private.play_count = 0;
        self.private.play_progress = 0;
        self.private.origin = MusicOrigin::default();
        self.private.last_modified = 0;
        if let ScrapeStatus::Failed(_) = &self.private.scrape_status {
            self.private.scrape_status = ScrapeStatus::Failed(String::new());
        }
    }
}

#[derive(Clone, Default, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub struct MusicScanProcess {}
