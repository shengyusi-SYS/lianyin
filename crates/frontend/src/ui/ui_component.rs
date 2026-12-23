//! UI 标记组件
//!
//! 用于标记 UI 实体的组件，方便 query 和事件关联。

use bevy::prelude::*;
use lianyin_share::structs::{library::LibraryId, music_list::MusicListId};

/// 播放音乐库按钮
#[derive(Component)]
pub struct UiPlayLibraryBtn {
    pub id: LibraryId,
    pub name: String,
    pub all: bool,
    pub endpoint_id: Option<String>,
}

/// 音乐库 ID 标记
#[derive(Component)]
pub struct UiLibraryId {
    pub id: LibraryId,
}

/// 播放列表 ID 标记
#[derive(Component)]
pub struct UiPlaylistId {
    pub id: MusicListId,
}
