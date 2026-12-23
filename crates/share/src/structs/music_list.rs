use serde::{Deserialize, Serialize};

use crate::structs::music::CoverHash;
use crate::structs::sharing::ContentSource;

pub type MusicListId = String;

fn music_list_visible_default() -> bool {
    true
}

/// 列表内容来源类型
#[derive(Clone, Default, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub enum SourceType {
    #[default]
    Explicit, // 用户手动添加（junction 表 list_music）
    Library,  // 库内所有歌曲（source_filter 含 library_id）
    Album,    // 专辑（source_filter 含 album + album_artist）
    Artist,   // 艺术家（source_filter 含 artist）
    AllSongs, // 全部歌曲
    RemoteLibraryBrowseMirror,
    RemoteLibraryWorkspaceSnapshot,
    RemoteMusiclistSnapshot,
}

impl SourceType {
    pub fn is_remote_library_family(&self) -> bool {
        matches!(
            self,
            SourceType::RemoteLibraryBrowseMirror | SourceType::RemoteLibraryWorkspaceSnapshot
        )
    }
}

/// 列表用途类型
#[derive(Clone, Default, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub enum ListKind {
    #[default]
    Queue, // 播放队列（自动创建，可被覆盖/GC）
    Collection, // 用户歌单（永久，用户管理）
}

/// 排序字段（本地 Invoke 和 P2P Request 共用）
#[derive(Clone, Copy, Default, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub enum SortField {
    #[default]
    Title,
    Artist,
    Album,
    Year,
    Duration,
    Genre,
    ArtistLetter,
    PlayCount,
    DateAdded,    // UUIDv7 id 自带时间序
    FileModified, // 扫描时记录的本地文件系统 mtime；仅本地库详情开放
    Random,       // ORDER BY random_rank
    SortOrder,    // explicit list 的自定义排序
}

/// 排序方向
#[derive(Clone, Copy, Default, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub enum SortOrder {
    #[default]
    Asc,
    Desc,
}

/// 统一的播放列表/歌单结构
#[derive(Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub struct MusicList {
    pub id: MusicListId,
    pub kind: ListKind,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub note: String,
    pub cover: CoverHash,
    pub creator: String,

    // 内容来源
    pub source_type: SourceType,
    pub source_filter: Option<serde_json::Value>,

    // 排序
    pub sort_by: SortField,
    pub sort_order: SortOrder,
    #[serde(default)]
    pub baseline_revision: u64,

    // 仅 Collection
    pub shared: bool,
    pub source_mode: Option<String>,
    pub source_data: Option<ContentSource>,

    // 统计
    pub music_count: i64,

    #[serde(default = "music_list_visible_default")]
    pub is_visible: bool,
}

impl Default for MusicList {
    fn default() -> Self {
        Self {
            id: MusicListId::default(),
            kind: ListKind::default(),
            name: String::default(),
            description: String::default(),
            note: String::default(),
            cover: CoverHash::default(),
            creator: String::default(),
            source_type: SourceType::default(),
            source_filter: Option::default(),
            sort_by: SortField::default(),
            sort_order: SortOrder::default(),
            baseline_revision: u64::default(),
            shared: bool::default(),
            source_mode: Option::default(),
            source_data: Option::default(),
            music_count: i64::default(),
            is_visible: music_list_visible_default(),
        }
    }
}

impl MusicList {
    pub fn can_be_shared(&self) -> bool {
        self.kind == ListKind::Collection && self.is_visible && self.source_data.is_none() && self.source_mode.is_none()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::structs::musiclist_display::MusicListDisplayMeta;
    use crate::structs::public_musiclist::{public_musiclist_display_meta_payload, public_musiclist_payload};
    use crate::structs::sharing::{ContentSource, SharedContentMode};

    use super::{ListKind, MusicList, SourceType};

    #[test]
    fn music_list_defaults_missing_description_and_note_to_empty_strings() {
        let legacy_payload = json!({
            "id": "list-a",
            "kind": "Collection",
            "name": "Legacy list",
            "cover": "",
            "creator": "device-a",
            "source_type": "Explicit",
            "source_filter": null,
            "sort_by": "SortOrder",
            "sort_order": "Asc",
            "baseline_revision": 0,
            "shared": false,
            "source_mode": null,
            "source_data": null,
            "music_count": 0,
            "is_visible": true
        });

        let decoded: MusicList = serde_json::from_value(legacy_payload).unwrap();
        assert_eq!(decoded.description, "");
        assert_eq!(decoded.note, "");

        let encoded = serde_json::to_value(&decoded).unwrap();

        assert_eq!(encoded.get("description"), Some(&json!("")));
        assert_eq!(encoded.get("note"), Some(&json!("")));
    }

    #[test]
    fn music_list_roundtrip_preserves_description_and_note() {
        let payload = json!({
            "id": "list-a",
            "kind": "Collection",
            "name": "New list",
            "description": "public description",
            "note": "private note",
            "cover": "",
            "creator": "device-a",
            "source_type": "Explicit",
            "source_filter": null,
            "sort_by": "SortOrder",
            "sort_order": "Asc",
            "baseline_revision": 0,
            "shared": false,
            "source_mode": null,
            "source_data": null,
            "music_count": 0,
            "is_visible": true
        });

        let decoded: MusicList = serde_json::from_value(payload).unwrap();
        assert_eq!(decoded.description, "public description");
        assert_eq!(decoded.note, "private note");

        let encoded = serde_json::to_value(&decoded).unwrap();

        assert_eq!(encoded.get("description"), Some(&json!("public description")));
        assert_eq!(encoded.get("note"), Some(&json!("private note")));
    }

    #[test]
    fn public_musiclist_payload_keeps_description_without_private_note_or_source_data() {
        let musiclist = MusicList {
            id: "list-a".to_string(),
            kind: ListKind::Collection,
            name: "Shared".to_string(),
            description: "public description".to_string(),
            note: "private note".to_string(),
            source_mode: Some("Favorited".to_string()),
            source_data: Some(ContentSource {
                auto_update: true,
                origin_endpoint_id: "origin-endpoint".to_string(),
                origin_id: "origin-list".to_string(),
                origin_display_name: "Origin".to_string(),
                mode: SharedContentMode::Favorited,
                ..Default::default()
            }),
            ..MusicList::default()
        };

        let value = serde_json::to_value(public_musiclist_payload(&musiclist)).unwrap();

        assert_eq!(value["description"], json!("public description"));
        assert!(value.get("note").is_none());
        assert!(value.get("source_mode").is_none());
        assert!(value.get("source_data").is_none());
        assert!(!value.to_string().contains("origin-endpoint"));
        assert!(!value.to_string().contains("private note"));
    }

    #[test]
    fn public_musiclist_display_meta_payload_sanitizes_nested_musiclist() {
        let meta = MusicListDisplayMeta {
            music_list: MusicList {
                id: "list-a".to_string(),
                description: "public description".to_string(),
                note: "private note".to_string(),
                source_data: Some(ContentSource {
                    auto_update: true,
                    origin_endpoint_id: "origin-endpoint".to_string(),
                    origin_id: "origin-list".to_string(),
                    origin_display_name: "Origin".to_string(),
                    mode: SharedContentMode::Favorited,
                    ..Default::default()
                }),
                ..MusicList::default()
            },
            resolved_cover_hash: "resolved-cover".to_string(),
        };

        let value = serde_json::to_value(public_musiclist_display_meta_payload(&meta)).unwrap();

        assert_eq!(value["music_list"]["description"], json!("public description"));
        assert_eq!(value["resolved_cover_hash"], json!("resolved-cover"));
        assert!(value["music_list"].get("note").is_none());
        assert!(value["music_list"].get("source_data").is_none());
        assert!(!value.to_string().contains("private note"));
        assert!(!value.to_string().contains("origin-endpoint"));
    }

    #[test]
    fn remote_library_music_list_source_distinguishes_browse_mirror_and_workspace_snapshot() {
        let browse = MusicList {
            source_type: SourceType::RemoteLibraryBrowseMirror,
            kind: ListKind::Queue,
            ..MusicList::default()
        };
        let snapshot = MusicList {
            source_type: SourceType::RemoteLibraryWorkspaceSnapshot,
            kind: ListKind::Queue,
            ..MusicList::default()
        };

        assert_ne!(browse.source_type, snapshot.source_type);
        assert!(browse.source_type.is_remote_library_family());
        assert!(snapshot.source_type.is_remote_library_family());
    }

    #[test]
    fn remote_musiclist_snapshot_materialize_source_contract_is_distinct_and_non_shareable() {
        let snapshot = MusicList {
            source_type: SourceType::RemoteMusiclistSnapshot,
            kind: ListKind::Collection,
            is_visible: false,
            ..MusicList::default()
        };

        assert_ne!(snapshot.source_type, SourceType::Explicit);
        assert!(!snapshot.source_type.is_remote_library_family());
        assert!(!snapshot.is_visible);
        assert!(!snapshot.can_be_shared());
        assert_eq!(
            serde_json::to_value(&snapshot.source_type).unwrap(),
            json!("RemoteMusiclistSnapshot")
        );
    }

    #[test]
    fn remote_musiclist_snapshot_materialize_shareability_only_adds_hidden_gate() {
        let collection = MusicList {
            source_type: SourceType::RemoteLibraryWorkspaceSnapshot,
            kind: ListKind::Collection,
            is_visible: true,
            ..MusicList::default()
        };

        assert!(collection.can_be_shared());
    }

    #[test]
    fn root_collection_can_be_shared() {
        let musiclist = MusicList {
            kind: ListKind::Collection,
            ..MusicList::default()
        };

        assert!(musiclist.can_be_shared());
    }

    #[test]
    fn derived_collection_cannot_be_shared() {
        let musiclist = MusicList {
            kind: ListKind::Collection,
            source_mode: Some("Cloned".into()),
            source_data: Some(ContentSource {
                auto_update: true,
                origin_endpoint_id: "endpoint-a".into(),
                origin_id: "remote-list".into(),
                origin_display_name: "Remote A".into(),
                mode: SharedContentMode::Cloned,
                resolved_cover_hash_snapshot: None,
                last_synced: None,
                updated_at: chrono::Utc::now(),
                subscription_state: Default::default(),
                content_sync_state: Default::default(),
                availability_state: Default::default(),
                source_state: Default::default(),
                access_state: Default::default(),
                last_seen_revision_id: None,
                last_sync_error: None,
                last_sync_attempt_at: None,
                last_successful_sync_at: None,
                next_auto_sync_after: None,
                last_track_resolution: None,
            }),
            ..MusicList::default()
        };

        assert!(!musiclist.can_be_shared());
    }

    #[test]
    fn orphaned_derived_collection_stays_non_shareable() {
        let musiclist = MusicList {
            kind: ListKind::Collection,
            source_mode: Some("Favorited".into()),
            ..MusicList::default()
        };

        assert!(!musiclist.can_be_shared());
    }

    #[test]
    fn queue_cannot_be_shared() {
        let musiclist = MusicList {
            kind: ListKind::Queue,
            ..MusicList::default()
        };

        assert!(!musiclist.can_be_shared());
    }
}
