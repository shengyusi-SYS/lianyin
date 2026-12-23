//! # Playlist 模块
//!
//! 提供播放列表（Queue）相关的处理方法。
//!
//! ## 方法列表
//!
//! - [`Handler::get_playlists_meta`] - 获取所有播放列表
//! - [`Handler::get_playlist`] - 获取指定播放列表
//! - [`Handler::delete_playlist`] - 删除指定播放列表
//! - [`Handler::play_playlist`] - 播放指定播放列表

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use anyhow::{Result, anyhow};
use lianyin_share::structs::{
    emit::EmitSenderTrait,
    invoke::{
        AddSearchMusicToPlaylistInvoke, AddSearchMusicToPlaylistReturn, CopyPlaylistVisibleOrderToZoneInvoke,
        CopyPlaylistVisibleOrderToZoneReturn, DeletePlaylistInvoke, DeletePlaylistReturn, GetPlaylistInvoke,
        GetPlaylistMetaReturn, GetPlaylistReturn, GetPlaylistTrackIndexInvoke, GetPlaylistTrackIndexReturn,
        GetPlaylistTracksInvoke, GetPlaylistTracksReturn, GetZoneWorkspaceSnapshotInvoke,
        GetZoneWorkspaceSnapshotReturn, LibraryPlayScope, MovePlaylistEntryInvoke, MovePlaylistEntryReturn,
        PlayPlaylistInvoke, PlaylistTrackEntry, QueueMutationIssue, QueueMutationIssueKind,
        QueueWorkspaceMutationOutcome, RemovePlaylistTrackInvoke, RemovePlaylistTrackReturn, ReorderPlaylistInvoke,
        ReorderPlaylistReturn, SetZoneWorkspaceCurrentQueueInvoke, SetZoneWorkspaceCurrentQueueReturn,
        ZoneQueueAddSource,
    },
    music::{MusicId, MusicListEntryId},
    music_list::{ListKind, MusicList, SourceType},
    player_state::{PlaybackOrderMode, PlayerState, QueuePlaybackState},
    playlist_order::{
        PlaylistEditableAuthoritySnapshot, PlaylistMoveAuthorityGuard, QueueWorkingOrderMeta,
        ResolvedPlaylistTrackOrderView, WorkingOrderAuthorityState,
    },
    query::{PlayCursor, SearchMatchMode, SearchTarget},
};
use tracing::{debug, info, warn};
use uuid::Uuid;

use super::Handler;
use crate::handler::PreciseGrantEntryPoint;
use crate::queue_working_order::summary_from_meta;

pub(crate) use lianyin_share::structs::zone_control::SourceQueueReusePolicy;

pub(crate) fn prefixed_queue_name(prefix: &str, label: &str) -> String {
    let label = label.trim();
    if label.is_empty() {
        prefix.to_string()
    } else if label == prefix || label.starts_with(&format!("{prefix}:")) {
        label.to_string()
    } else {
        format!("{prefix}: {label}")
    }
}

pub(crate) fn queue_name_for_library(label: &str) -> String {
    prefixed_queue_name("Lib", label)
}

pub(crate) fn queue_name_for_library_all(label: &str) -> String {
    let label = label.trim();
    if label.is_empty() {
        prefixed_queue_name("Lib", "ALL")
    } else {
        prefixed_queue_name("Lib", &format!("{label}-ALL"))
    }
}

pub(crate) fn queue_name_for_library_scope(label: &str, play_scope: LibraryPlayScope) -> String {
    match play_scope {
        LibraryPlayScope::Directory => queue_name_for_library(label),
        LibraryPlayScope::AllSubtree => queue_name_for_library_all(label),
    }
}

pub(crate) fn queue_name_for_remote_library(label: &str) -> String {
    prefixed_queue_name("RLib", label)
}

pub(crate) fn queue_name_for_remote_library_all(label: &str) -> String {
    let label = label.trim();
    if label.is_empty() {
        prefixed_queue_name("RLib", "ALL")
    } else {
        prefixed_queue_name("RLib", &format!("{label}-ALL"))
    }
}

pub(crate) fn queue_name_for_remote_library_scope(label: &str, play_scope: LibraryPlayScope) -> String {
    match play_scope {
        LibraryPlayScope::Directory => queue_name_for_remote_library(label),
        LibraryPlayScope::AllSubtree => queue_name_for_remote_library_all(label),
    }
}

pub(crate) fn queue_name_for_musiclist(label: &str) -> String {
    prefixed_queue_name("ML", label)
}

pub(crate) fn queue_name_for_all_songs() -> String {
    prefixed_queue_name("All", "全部歌曲")
}

pub(crate) fn queue_name_for_album(label: &str) -> String {
    prefixed_queue_name("Alb", label)
}

pub(crate) fn queue_name_for_artist(label: &str) -> String {
    prefixed_queue_name("Art", label)
}

pub(crate) fn queue_name_for_search(label: &str) -> String {
    prefixed_queue_name("Search", label)
}

pub(crate) fn search_playback_source_filter(
    keyword: &str,
    endpoint_id: Option<&str>,
    match_mode: SearchMatchMode,
    target: SearchTarget,
) -> serde_json::Value {
    serde_json::json!({
        "purpose": "PlaybackContext",
        "keyword": keyword.trim(),
        "endpoint_id": endpoint_id.unwrap_or_default(),
        "match_mode": match_mode,
        "target": target,
    })
}

mod helpers;

mod workspace;

mod playback;

mod queue;

mod crud;

mod collaboration;
mod management;
mod submission;
mod transfer;
mod workspace_edits;

mod reorder;

#[cfg(test)]
mod tests;
