//! Querying and editing saved collections is independent of the active queue.
use super::CollectionPage;
use lianyin_share::structs::{
    invoke::EditMusiclistFieldsInvoke,
    music::{MusicId, MusicListEntryId, TrackSelection},
    music_list::MusicListId,
    playlist_order::PlaylistMoveTarget,
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MusicCommand {
    Detail {
        music_id: MusicId,
        #[serde(default)]
        member_id: Option<i64>,
    },
    Lyrics {
        music_id: MusicId,
        offset: u32,
        limit: u32,
    },
    Liked {
        music_id: MusicId,
        #[serde(default)]
        selection: Option<TrackSelection>,
    },
    SetLiked {
        music_id: MusicId,
        liked: bool,
        #[serde(default)]
        selection: Option<TrackSelection>,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaylistCommand {
    Details {
        musiclist_id: MusicListId,
    },
    Create {
        name: String,
        description: String,
        note: String,
    },
    Edit(EditMusiclistFieldsInvoke),
    Delete {
        musiclist_id: MusicListId,
    },
    Append {
        musiclist_id: MusicListId,
        music_id: MusicId,
        #[serde(default)]
        selection: Option<TrackSelection>,
    },
    Remove {
        musiclist_id: MusicListId,
        entry_id: MusicListEntryId,
    },
    Move {
        musiclist_id: MusicListId,
        entry_id: MusicListEntryId,
        target: PlaylistMoveTarget,
    },
    Share {
        musiclist_id: MusicListId,
        shared: bool,
    },
    Import {
        file_path: String,
    },
    Confirm {
        musiclist_id: MusicListId,
        name: Option<String>,
    },
    Cancel {
        musiclist_id: MusicListId,
    },
    Export {
        musiclist_id: MusicListId,
        destination_directory: Option<String>,
    },
    Remote {
        endpoint_id: String,
        #[serde(flatten)]
        page: CollectionPage,
    },
    Favorite {
        endpoint_id: String,
        musiclist_id: MusicListId,
    },
    Unfavorite {
        musiclist_id: MusicListId,
    },
}
