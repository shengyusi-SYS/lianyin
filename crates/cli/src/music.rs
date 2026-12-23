//! Saved playlists have no Zone target. Existing catalog reads and update
//! operations use the same requests and continuation tokens as their older names.
use std::path::PathBuf;

use super::{
    args::{CollectionPageArgs, TrackPageArgs},
    queue::Destination,
};
use clap::{ArgAction, Args, Subcommand};
use lianyin_local_ipc::contract::{
    CliCommand, CliError, CliErrorCode, LibraryCommand, MusicCommand, PlaybackCommand, PlaylistCommand, UpdateCommand,
};
use lianyin_share::structs::{
    catalog_metadata::CatalogUpdateTarget,
    invoke::EditMusiclistFieldsInvoke,
    music::{MusicId, MusicListEntryId, TrackSelection},
};

pub(super) fn parse_selection(value: &str) -> Result<TrackSelection, serde_json::Error> {
    serde_json::from_str(value)
}

#[derive(Debug, Subcommand)]
pub(super) enum Music {
    /// Search by title or artist.
    Search {
        keyword: String,
        #[arg(long)]
        library_id: Option<String>,
        #[command(flatten)]
        page: TrackPageArgs,
    },
    /// Show metadata, file details and local copies.
    Detail {
        music_id: MusicId,
        #[arg(long)]
        member_id: Option<i64>,
    },
    /// Show lyrics, one page of lines at a time.
    Lyrics {
        music_id: MusicId,
        #[command(flatten)]
        page: TrackPageArgs,
    },
    /// Check whether a track is liked.
    Liked {
        music_id: MusicId,
        /// JSON selection from music detail for this release position.
        #[arg(long,value_parser=parse_selection)]
        selection: Option<TrackSelection>,
    },
    /// Add to liked music.
    Like {
        music_id: MusicId,
        /// JSON selection from music detail for this release position.
        #[arg(long,value_parser=parse_selection)]
        selection: Option<TrackSelection>,
    },
    /// Remove from liked music.
    Unlike {
        music_id: MusicId,
        /// JSON selection from music detail for this release position.
        #[arg(long,value_parser=parse_selection)]
        selection: Option<TrackSelection>,
    },
}

impl Music {
    pub(super) fn into_command(self) -> CliCommand {
        CliCommand::Music(match self {
            Self::Search {
                keyword,
                library_id,
                page,
            } => {
                return CliCommand::Library(LibraryCommand::Search {
                    keyword,
                    library_id,
                    offset: page.offset,
                    limit: page.limit,
                });
            }
            Self::Detail { music_id, member_id } => MusicCommand::Detail { music_id, member_id },
            Self::Lyrics { music_id, page } => MusicCommand::Lyrics {
                music_id,
                offset: page.offset,
                limit: page.limit,
            },
            Self::Liked { music_id, selection } => MusicCommand::Liked { music_id, selection },
            Self::Like { music_id, selection } => MusicCommand::SetLiked {
                music_id,
                liked: true,
                selection,
            },
            Self::Unlike { music_id, selection } => MusicCommand::SetLiked {
                music_id,
                liked: false,
                selection,
            },
        })
    }
}

#[derive(Debug, Args)]
#[group(required = true, multiple = true)]
pub(super) struct Edits {
    #[arg(long)]
    name: Option<String>,
    #[arg(long)]
    description: Option<String>,
    #[arg(long)]
    note: Option<String>,
}

#[derive(Debug, Subcommand)]
pub(super) enum Playlist {
    /// List local and favorited playlists.
    List(CollectionPageArgs),
    /// Show metadata and available actions.
    Details { musiclist_id: String },
    /// Read ordered tracks and their entry IDs, including duplicates.
    Tracks {
        musiclist_id: String,
        #[command(flatten)]
        page: TrackPageArgs,
    },
    /// Create an empty playlist.
    Create {
        name: String,
        #[arg(long, default_value = "")]
        description: String,
        #[arg(long, default_value = "")]
        note: String,
    },
    /// Set the supplied fields only. Use an empty string to clear the description or note.
    Edit {
        musiclist_id: String,
        #[command(flatten)]
        fields: Edits,
    },
    /// Delete a local playlist.
    Delete { musiclist_id: String },
    /// Append one track to a playlist.
    Append {
        musiclist_id: String,
        music_id: MusicId,
        /// JSON selection from music detail for this release position.
        #[arg(long,value_parser=parse_selection)]
        selection: Option<TrackSelection>,
    },
    /// Remove one occurrence using its entry ID.
    Remove {
        musiclist_id: String,
        entry_id: MusicListEntryId,
    },
    /// Move one entry before/after another or to the beginning/end.
    Move {
        musiclist_id: String,
        #[arg(requires = "destination")]
        entry_id: MusicListEntryId,
        #[command(flatten)]
        destination: Destination,
    },
    /// Change whether this playlist is shared.
    Share {
        musiclist_id: String,
        #[arg(action=ArgAction::Set)]
        shared: bool,
    },
    /// Preview a local playlist import. Confirm or cancel the returned draft ID.
    Import { file: PathBuf },
    /// Save a previewed import as a playlist.
    Confirm {
        draft_id: String,
        #[arg(long)]
        name: Option<String>,
    },
    /// Discard an import draft.
    Cancel { draft_id: String },
    /// Export a playlist as M3U8.
    Export {
        musiclist_id: String,
        #[arg(long)]
        directory: Option<PathBuf>,
    },
    /// List playlists shared by one device.
    Remote {
        #[arg(long)]
        endpoint_id: String,
        #[command(flatten)]
        page: CollectionPageArgs,
    },
    /// Favorite a remote playlist using the remote ID.
    Favorite {
        #[arg(long)]
        endpoint_id: String,
        musiclist_id: String,
    },
    /// Start an update using the local favorite ID.
    Sync { musiclist_id: String },
    /// Remove a favorite using its local ID.
    Unfavorite { musiclist_id: String },
}

fn absolute_path(path: PathBuf) -> Result<String, CliError> {
    std::path::absolute(path)
        .map_err(|error| CliError::new(CliErrorCode::InvalidArgument, error.to_string()))?
        .into_os_string()
        .into_string()
        .map_err(|_| CliError::new(CliErrorCode::InvalidArgument, "path must be UTF-8"))
}

impl Playlist {
    pub(super) fn into_command(self) -> Result<CliCommand, CliError> {
        Ok(CliCommand::Playlist(match self {
            Self::List(page) => return Ok(CliCommand::Playback(PlaybackCommand::Collections(page.into_page()))),
            Self::Tracks { musiclist_id, page } => {
                return Ok(CliCommand::Playback(PlaybackCommand::CollectionTracks {
                    collection_id: musiclist_id,
                    offset: page.offset,
                    limit: page.limit,
                }));
            }
            Self::Sync { musiclist_id } => {
                return Ok(CliCommand::Update(UpdateCommand::Start {
                    target: CatalogUpdateTarget::Musiclist(musiclist_id),
                }));
            }
            Self::Details { musiclist_id } => PlaylistCommand::Details { musiclist_id },
            Self::Create {
                name,
                description,
                note,
            } => PlaylistCommand::Create {
                name,
                description,
                note,
            },
            Self::Edit { musiclist_id, fields } => PlaylistCommand::Edit(EditMusiclistFieldsInvoke {
                musiclist_id,
                name: fields.name,
                description: fields.description,
                note: fields.note,
            }),
            Self::Delete { musiclist_id } => PlaylistCommand::Delete { musiclist_id },
            Self::Append {
                musiclist_id,
                music_id,
                selection,
            } => PlaylistCommand::Append {
                musiclist_id,
                music_id,
                selection,
            },
            Self::Remove { musiclist_id, entry_id } => PlaylistCommand::Remove { musiclist_id, entry_id },
            Self::Move {
                musiclist_id,
                entry_id,
                destination,
            } => PlaylistCommand::Move {
                musiclist_id,
                entry_id,
                target: destination
                    .target()
                    .ok_or_else(|| CliError::new(CliErrorCode::InvalidArgument, "select a move destination"))?,
            },
            Self::Share { musiclist_id, shared } => PlaylistCommand::Share { musiclist_id, shared },
            Self::Import { file } => PlaylistCommand::Import {
                file_path: absolute_path(file)?,
            },
            Self::Confirm { draft_id, name } => PlaylistCommand::Confirm {
                musiclist_id: draft_id,
                name,
            },
            Self::Cancel { draft_id } => PlaylistCommand::Cancel { musiclist_id: draft_id },
            Self::Export {
                musiclist_id,
                directory,
            } => PlaylistCommand::Export {
                musiclist_id,
                destination_directory: directory.map(absolute_path).transpose()?,
            },
            Self::Remote { endpoint_id, page } => PlaylistCommand::Remote {
                endpoint_id,
                page: page.into_page(),
            },
            Self::Favorite {
                endpoint_id,
                musiclist_id,
            } => PlaylistCommand::Favorite {
                endpoint_id,
                musiclist_id,
            },
            Self::Unfavorite { musiclist_id } => PlaylistCommand::Unfavorite { musiclist_id },
        }))
    }
}
