use super::preferences::Locale;
use clap::{Args, Subcommand};
use lianyin_local_ipc::contract::{CliError, CliErrorCode, QueueCommand};
use lianyin_share::EndpointId;
use lianyin_share::structs::{
    invoke::{QueueInsertPosition, ZoneQueueAddSource},
    music::{MusicId, MusicListEntryId},
    playlist_order::PlaylistMoveTarget,
    zone_control::ZoneQueueReadVersion,
};

use super::args::TrackPageArgs;

#[derive(Debug, Args)]
pub(super) struct QueueArgs {
    #[command(subcommand)]
    pub(super) command: QueueSubcommand,
}

#[derive(Debug, Subcommand)]
pub(super) enum QueueSubcommand {
    /// List a region's queues in workspace order.
    List {
        #[arg(long)]
        zone: Option<String>,
        #[arg(long, requires = "zone")]
        host: Option<EndpointId>,
        #[command(flatten)]
        page: TrackPageArgs,
    },
    /// Browse entries in playback order; defaults to the selected queue.
    Tracks {
        queue_id: Option<String>,
        #[arg(long)]
        zone: Option<String>,
        #[arg(long, requires = "zone")]
        host: Option<EndpointId>,
        /// Reuse the version returned by the previous page; reject changed queues.
        #[arg(long, value_parser = parse_queue_version)]
        expected_version: Option<ZoneQueueReadVersion>,
        #[command(flatten)]
        page: TrackPageArgs,
    },
    /// Select this client's browsing queue without changing Zone playback.
    Select {
        queue_id: Option<String>,
        #[arg(long)]
        zone: Option<String>,
        #[arg(long, requires = "zone")]
        host: Option<EndpointId>,
    },
    /// Add a track to the selected queue, or to --queue-id.
    Add {
        #[arg(long)]
        zone: Option<String>,
        #[arg(long, requires = "zone")]
        host: Option<EndpointId>,
        music_id: Option<MusicId>,
        /// JSON selection from a local catalog row.
        #[arg(long, requires = "music_id",value_parser=super::music::parse_selection)]
        selection: Option<lianyin_share::structs::music::TrackSelection>,
        #[arg(long)]
        queue_id: Option<String>,
        #[arg(long)]
        next: bool,
    },
    /// Remove one entry, including a specific occurrence of a repeated track.
    Remove {
        #[arg(long)]
        zone: Option<String>,
        #[arg(long, requires = "zone")]
        host: Option<EndpointId>,
        entry_id: Option<MusicListEntryId>,
        #[arg(long)]
        queue_id: Option<String>,
    },
    /// Move one entry before/after another, or to the first/last position.
    Move(MoveArgs),
    /// Rename a queue.
    Rename {
        #[arg(long)]
        zone: Option<String>,
        #[arg(long, requires = "zone")]
        host: Option<EndpointId>,
        #[arg(long)]
        expected_name: Option<String>,
        queue_id: Option<String>,
        name: Option<String>,
    },
    /// Delete a queue.
    Delete {
        #[arg(long)]
        zone: Option<String>,
        #[arg(long, requires = "zone")]
        host: Option<EndpointId>,
        /// Reject a changed queue list using the revision returned by queue list.
        #[arg(long)]
        expected_revision: Option<u64>,
        queue_id: Option<String>,
    },
    /// Move a queue before another, or to the end of the workspace.
    Reorder {
        #[arg(long)]
        zone: Option<String>,
        #[arg(long, requires = "zone")]
        host: Option<EndpointId>,
        /// Reject a changed queue list using the revision returned by queue list.
        #[arg(long)]
        expected_revision: Option<u64>,
        queue_id: Option<String>,
        #[arg(long = "before")]
        before_queue_id: Option<String>,
    },
    /// Keep one queue and remove the others from this region.
    ClearOthers {
        #[arg(long)]
        zone: Option<String>,
        #[arg(long, requires = "zone")]
        host: Option<EndpointId>,
        /// Reject a changed queue list using the revision returned by queue list.
        #[arg(long)]
        expected_revision: Option<u64>,
        #[arg(long = "keep")]
        keep_queue_id: Option<String>,
    },
    /// Copy a queue, its orders and remembered entry to another region.
    Copy {
        queue_id: Option<String>,
        #[arg(long)]
        source_zone: Option<String>,
        #[arg(long, requires = "source_zone")]
        source_host: Option<EndpointId>,
        #[arg(long, value_parser = parse_queue_version)]
        expected_version: Option<ZoneQueueReadVersion>,
        #[arg(long = "to-zone")]
        zone: String,
        #[arg(long = "to-host")]
        host: Option<EndpointId>,
        #[arg(long)]
        expected_revision: Option<u64>,
        #[arg(long)]
        name: Option<String>,
    },
    /// Save the current queue order as a collection.
    Save {
        #[arg(long)]
        zone: Option<String>,
        #[arg(long, requires = "zone")]
        host: Option<EndpointId>,
        #[arg(long, value_parser = parse_queue_version)]
        expected_version: Option<ZoneQueueReadVersion>,
        queue_id: Option<String>,
        name: Option<String>,
    },
}

fn parse_queue_version(value: &str) -> Result<ZoneQueueReadVersion, String> {
    serde_json::from_str(value).map_err(|error| error.to_string())
}

#[derive(Debug, Args)]
pub(super) struct MoveArgs {
    #[arg(long)]
    pub(super) zone: Option<String>,
    #[arg(long, requires = "zone")]
    pub(super) host: Option<EndpointId>,
    pub(super) entry_id: Option<MusicListEntryId>,
    #[arg(long)]
    pub(super) queue_id: Option<String>,
    #[command(flatten)]
    pub(super) destination: Destination,
}

#[derive(Debug, Args)]
#[group(id = "destination", multiple = false)]
pub(super) struct Destination {
    #[arg(long)]
    before: Option<MusicListEntryId>,
    #[arg(long)]
    after: Option<MusicListEntryId>,
    #[arg(long)]
    first: bool,
    #[arg(long)]
    last: bool,
}

impl Destination {
    pub(super) fn target(&self) -> Option<PlaylistMoveTarget> {
        if let Some(id) = &self.before {
            Some(PlaylistMoveTarget::Before(id.clone()))
        } else if let Some(id) = &self.after {
            Some(PlaylistMoveTarget::After(id.clone()))
        } else if self.first {
            Some(PlaylistMoveTarget::Head)
        } else if self.last {
            Some(PlaylistMoveTarget::Tail)
        } else {
            None
        }
    }
}

impl QueueArgs {
    pub(super) fn into_command(self, locale: Locale) -> Result<QueueCommand, CliError> {
        let missing = || {
            CliError::new(
                CliErrorCode::InvalidArgument,
                locale.text(
                    "Choose an object interactively or supply its ID.",
                    "请交互选择对象或提供其 ID。",
                ),
            )
        };
        Ok(match self.command {
            QueueSubcommand::List { zone, host, page } => QueueCommand::List {
                zone,
                host,
                offset: page.offset,
                limit: page.limit,
            },
            QueueSubcommand::Tracks {
                queue_id,
                zone,
                host,
                expected_version,
                page,
            } => QueueCommand::Tracks {
                queue_id,
                zone,
                host,
                expected_version,
                offset: page.offset,
                limit: page.limit,
            },
            QueueSubcommand::Select { queue_id, zone, host } => QueueCommand::Select {
                queue_id: queue_id.ok_or_else(missing)?,
                zone,
                host,
            },
            QueueSubcommand::Add {
                zone,
                host,
                music_id,
                selection,
                queue_id,
                next,
            } => QueueCommand::Add {
                zone,
                host,
                source: ZoneQueueAddSource::Music {
                    selection,
                    music_id: music_id.ok_or_else(missing)?,
                    endpoint_id: None,
                },
                queue_id,
                position: if next {
                    QueueInsertPosition::Next
                } else {
                    QueueInsertPosition::End
                },
            },
            QueueSubcommand::Remove {
                zone,
                host,
                entry_id,
                queue_id,
            } => QueueCommand::Remove {
                zone,
                host,
                entry_id: entry_id.ok_or_else(missing)?,
                queue_id,
            },
            QueueSubcommand::Move(args) => QueueCommand::Move {
                zone: args.zone,
                host: args.host,
                context: None,
                entry_id: args.entry_id.ok_or_else(missing)?,
                queue_id: args.queue_id,
                target: args.destination.target().ok_or_else(missing)?,
            },
            QueueSubcommand::Rename {
                zone,
                host,
                expected_name,
                queue_id,
                name,
            } => QueueCommand::Rename {
                zone,
                host,
                expected_name,
                queue_id: queue_id.ok_or_else(missing)?,
                name: name.ok_or_else(missing)?,
            },
            QueueSubcommand::Delete {
                zone,
                host,
                expected_revision,
                queue_id,
            } => QueueCommand::Delete {
                zone,
                host,
                expected_revision,
                queue_id: queue_id.ok_or_else(missing)?,
            },
            QueueSubcommand::Reorder {
                zone,
                host,
                expected_revision,
                queue_id,
                before_queue_id,
            } => QueueCommand::Reorder {
                zone,
                host,
                expected_revision,
                queue_id: queue_id.ok_or_else(missing)?,
                before_queue_id,
            },
            QueueSubcommand::ClearOthers {
                zone,
                host,
                expected_revision,
                keep_queue_id,
            } => QueueCommand::ClearOthers {
                zone,
                host,
                expected_revision,
                keep_queue_id,
            },
            QueueSubcommand::Copy {
                queue_id,
                source_zone,
                source_host,
                expected_version,
                zone,
                host,
                expected_revision,
                name,
            } => QueueCommand::Copy {
                queue_id: queue_id.ok_or_else(missing)?,
                source_zone,
                source_host,
                expected_version,
                zone,
                host,
                expected_revision,
                name,
            },
            QueueSubcommand::Save {
                zone,
                host,
                expected_version,
                queue_id,
                name,
            } => QueueCommand::Save {
                zone,
                host,
                expected_version,
                queue_id: queue_id.ok_or_else(missing)?,
                name: name.ok_or_else(missing)?,
            },
        })
    }

    pub(super) fn needs_selection(&self) -> bool {
        match &self.command {
            QueueSubcommand::Select { queue_id, .. } => queue_id.is_none(),
            QueueSubcommand::Add { music_id, .. } => music_id.is_none(),
            QueueSubcommand::Remove { entry_id, .. } => entry_id.is_none(),
            QueueSubcommand::Move(args) => args.entry_id.is_none() || args.destination.target().is_none(),
            QueueSubcommand::Rename { queue_id, name, .. } | QueueSubcommand::Save { queue_id, name, .. } => {
                queue_id.is_none() || name.is_none()
            }
            QueueSubcommand::Delete { queue_id, .. }
            | QueueSubcommand::Reorder { queue_id, .. }
            | QueueSubcommand::Copy { queue_id, .. } => queue_id.is_none(),
            _ => false,
        }
    }
}
