use serde::{Deserialize, Serialize};

use super::{
    music::CoverHash,
    music_list::{ListKind, MusicList, MusicListId, SortField, SortOrder, SourceType},
    musiclist_display::MusicListDisplayMeta,
};

#[derive(Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub struct PublicMusicList {
    pub id: MusicListId,
    pub kind: ListKind,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub cover: CoverHash,
    pub creator: String,
    pub source_type: SourceType,
    pub source_filter: Option<serde_json::Value>,
    pub sort_by: SortField,
    pub sort_order: SortOrder,
    #[serde(default)]
    pub baseline_revision: u64,
    pub shared: bool,
    pub music_count: i64,
    #[serde(default = "default_visible")]
    pub is_visible: bool,
}

#[derive(Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub struct PublicMusicListDisplayMeta {
    pub music_list: PublicMusicList,
    pub resolved_cover_hash: CoverHash,
}

fn default_visible() -> bool {
    true
}

pub fn public_musiclist_payload(musiclist: &MusicList) -> PublicMusicList {
    PublicMusicList {
        id: musiclist.id.clone(),
        kind: musiclist.kind.clone(),
        name: musiclist.name.clone(),
        description: musiclist.description.clone(),
        cover: musiclist.cover.clone(),
        creator: musiclist.creator.clone(),
        source_type: musiclist.source_type.clone(),
        source_filter: musiclist.source_filter.clone(),
        sort_by: musiclist.sort_by,
        sort_order: musiclist.sort_order,
        baseline_revision: musiclist.baseline_revision,
        shared: musiclist.shared,
        music_count: musiclist.music_count,
        is_visible: musiclist.is_visible,
    }
}

pub fn public_musiclist_display_meta_payload(meta: &MusicListDisplayMeta) -> PublicMusicListDisplayMeta {
    PublicMusicListDisplayMeta {
        music_list: public_musiclist_payload(&meta.music_list),
        resolved_cover_hash: meta.resolved_cover_hash.clone(),
    }
}

impl From<PublicMusicList> for MusicList {
    fn from(public: PublicMusicList) -> Self {
        Self {
            id: public.id,
            kind: public.kind,
            name: public.name,
            description: public.description,
            note: String::new(),
            cover: public.cover,
            creator: public.creator,
            source_type: public.source_type,
            source_filter: public.source_filter,
            sort_by: public.sort_by,
            sort_order: public.sort_order,
            baseline_revision: public.baseline_revision,
            shared: public.shared,
            source_mode: None,
            source_data: None,
            music_count: public.music_count,
            is_visible: public.is_visible,
        }
    }
}

impl From<PublicMusicListDisplayMeta> for MusicListDisplayMeta {
    fn from(public: PublicMusicListDisplayMeta) -> Self {
        Self {
            music_list: public.music_list.into(),
            resolved_cover_hash: public.resolved_cover_hash,
        }
    }
}
