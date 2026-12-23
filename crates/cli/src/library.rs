use clap::{Args, Subcommand};
use lianyin_local_ipc::contract::{CliError, CliErrorCode, LibraryCommand, LibraryListScope};
use lianyin_share::structs::external_source::ExternalLibraryScope;
use lianyin_share::structs::invoke::LibraryCursor;
use lianyin_share::structs::query::MusicCursor;
use std::time::Duration;

use super::wait::WaitOptions;

#[derive(Debug, Args)]
#[command(
    after_help = "Examples:\n  lianyinctl library add --path /mnt/music\n  lianyinctl library list --root\n  lianyinctl library list --parent <LOCAL-LIBRARY-ID>\n  lianyinctl library tracks --library-id <LOCAL-LIBRARY-ID> --limit 50\n  lianyinctl library scan-status\n\nFor saved WebDAV/Navidrome connections use add-external --help. Keep the returned local library ID even if its initial scan/update could not start. Lists are paged; preserve the scope and returned continuation."
)]
pub(super) struct LibraryArgs {
    #[command(subcommand)]
    command: LibrarySubcommand,
}

#[derive(Debug, Subcommand)]
enum LibrarySubcommand {
    /// Browse root libraries by default, or one parent's direct children.
    List {
        #[arg(long = "id")]
        ids: Vec<String>,
        #[arg(long, conflicts_with = "parent")]
        root: bool,
        #[arg(long, conflicts_with = "root")]
        parent: Option<String>,
        #[command(flatten)]
        page: LibraryPageArgs,
    },
    /// Save a local or mounted directory and submit its initial scan.
    ///
    /// Omit --path to choose a source interactively.
    Add {
        #[arg(long)]
        path: Option<String>,
        /// Treat this folder as network storage before its first scan.
        #[arg(long, requires = "path")]
        network_mount: bool,
    },
    /// Create a library from one explicitly selected scope of a saved source.
    AddExternal {
        #[arg(long)]
        source_id: String,
        #[arg(long, default_value = "")]
        name: String,
        #[command(flatten)]
        scope: ExternalScopeArgs,
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        auto_update: bool,
    },
    /// Change local root scanning settings; unspecified settings are preserved.
    SetScanPolicy {
        #[arg(long)]
        library_id: String,
        #[command(flatten)]
        changes: ScanPolicyChanges,
    },
    /// Change automatic updates for an external library or Lianyin subscription.
    SetAutoUpdate {
        #[arg(long)]
        library_id: String,
        #[arg(long, action = clap::ArgAction::Set)]
        enabled: bool,
    },
    /// Set this library's shared scope; network sharing and peer grants still apply.
    SetShared {
        #[arg(long)]
        library_id: String,
        #[arg(long, action = clap::ArgAction::Set)]
        enabled: bool,
    },
    /// Retire the library relationship, preserving catalog records and original files.
    Remove {
        #[arg(long)]
        library_id: String,
    },
    /// Start scanning an existing library.
    ///
    /// For local files read scan-status. For an external or subscribed library
    /// read update status using the same local library ID.
    Scan {
        /// Wait for this scan or external catalog update to settle.
        #[arg(long)]
        wait: bool,
        #[arg(long)]
        library_id: String,
    },
    /// Submit root-library rescans, leaving already-busy roots running.
    ScanAll,
    /// Stop enumeration for this activity; committed metadata work continues.
    ///
    /// Read scan-status or use scan-wait to observe draining. Auto-watch stays enabled.
    ScanStop {
        #[arg(long)]
        library_id: String,
        #[arg(long)]
        activity_id: String,
    },
    /// Read root activity and its retained result, or page current root counts.
    ///
    /// Use --library-id for a local root's latest activity. Its final counts
    /// describe root content at settlement, not work performed by one scan.
    ScanStatus {
        #[arg(long, conflicts_with = "cursor")]
        library_id: Option<String>,
        #[command(flatten)]
        page: LibraryPageArgs,
    },
    /// Observe a local root scan until it settles. Ctrl-C only stops observing.
    #[command(
        after_help = "Exit status: 0 settled without scan/content failures; 5 stopped or settled with failures;\n3 observation timed out/unavailable; 130 interrupted by Ctrl-C. Query errors keep their own exit status.\n\nUse the activity ID returned by library scan to observe that submission. Without it, bind to the first retained activity found. Counts describe library content when the scan finishes. External and subscribed libraries use update wait."
    )]
    ScanWait {
        #[arg(long)]
        library_id: String,
        /// Observe this activity; otherwise bind to the first activity found.
        #[arg(long)]
        activity_id: Option<String>,
        /// Seconds to wait; background work continues after timeout.
        #[arg(long, default_value_t = 300, value_parser = clap::value_parser!(u32).range(1..))]
        timeout: u32,
    },
    /// Browse tracks in a library or across the catalog.
    Tracks {
        #[arg(long)]
        library_id: Option<String>,
        /// Cursor from Next page or JSON next_cursor.
        #[arg(long, value_parser = parse_cursor)]
        cursor: Option<MusicCursor>,
        #[arg(long, default_value_t = 50, value_parser = clap::value_parser!(u32).range(1..=2000))]
        limit: u32,
    },
    /// Search tracks by title or artist.
    Search {
        #[arg(long)]
        library_id: Option<String>,
        #[arg(long)]
        keyword: String,
        #[arg(long, default_value_t = 0)]
        offset: u32,
        #[arg(long, default_value_t = 50, value_parser = clap::value_parser!(u32).range(1..=2000))]
        limit: u32,
    },
}

#[derive(Debug, Args)]
struct LibraryPageArgs {
    /// Cursor from Next page or JSON next_cursor.
    #[arg(long, value_parser = parse_library_cursor)]
    cursor: Option<LibraryCursor>,
    #[arg(long, default_value_t = 50, value_parser = clap::value_parser!(u32).range(1..=2000))]
    limit: u32,
}

#[derive(Debug, Args)]
#[group(required = true, multiple = false)]
struct ExternalScopeArgs {
    #[arg(long)]
    webdav_path: Option<String>,
    #[arg(long)]
    music_folder_id: Option<String>,
    #[arg(long)]
    navidrome_all: bool,
}

#[derive(Debug, Args)]
#[group(required = true, multiple = true)]
struct ScanPolicyChanges {
    /// Override this root's playback retention or resume following its default.
    #[arg(long, value_parser = ["inherit", "direct", "cache", "save"])]
    retention: Option<String>,
    /// Classify the root as a network mount or a local folder.
    #[arg(long, action = clap::ArgAction::Set)]
    network_mount: Option<bool>,
    #[arg(long, action = clap::ArgAction::Set)]
    basic_mode: Option<bool>,
    /// Watch for future file changes.
    #[arg(long, action = clap::ArgAction::Set)]
    auto_watch: Option<bool>,
}

impl LibraryArgs {
    pub(super) fn guided_add() -> Self {
        Self {
            command: LibrarySubcommand::Add {
                path: None,
                network_mount: false,
            },
        }
    }

    pub(super) fn needs_source_selection(&self) -> bool {
        matches!(&self.command, LibrarySubcommand::Add { path: None, .. })
    }

    pub(super) fn wait_for_scan(&self) -> bool {
        matches!(self.command, LibrarySubcommand::Scan { wait: true, .. })
    }

    pub(super) fn wait_options(&self) -> Option<WaitOptions> {
        match &self.command {
            LibrarySubcommand::ScanWait {
                activity_id, timeout, ..
            } => Some(WaitOptions {
                timeout: Duration::from_secs(u64::from(*timeout)),
                expected_id: activity_id.clone(),
            }),
            _ => None,
        }
    }

    pub(super) fn into_command(self) -> Result<LibraryCommand, CliError> {
        Ok(match self.command {
            LibrarySubcommand::List {
                ids,
                root,
                parent,
                page,
            } => LibraryCommand::List {
                scope: if root {
                    LibraryListScope::Root
                } else if let Some(parent_id) = parent {
                    LibraryListScope::Parent { parent_id }
                } else if ids.is_empty() {
                    LibraryListScope::Root
                } else {
                    LibraryListScope::Any
                },
                ids,
                cursor: page.cursor,
                limit: page.limit,
            },
            LibrarySubcommand::Add { path, network_mount } => LibraryCommand::Add {
                network_mount,
                path: path.ok_or_else(|| {
                    CliError::new(
                        CliErrorCode::InvalidArgument,
                        "library add requires --path when not interactive",
                    )
                })?,
            },
            LibrarySubcommand::AddExternal {
                source_id,
                name,
                scope,
                auto_update,
            } => {
                let scope = match (scope.webdav_path, scope.music_folder_id, scope.navidrome_all) {
                    (Some(path), None, false) => ExternalLibraryScope::WebDav { path },
                    (None, Some(id), false) => ExternalLibraryScope::Navidrome {
                        music_folder_id: Some(id),
                    },
                    (None, None, true) => ExternalLibraryScope::Navidrome { music_folder_id: None },
                    _ => {
                        return Err(CliError::new(
                            CliErrorCode::InvalidArgument,
                            "select exactly one source scope",
                        ));
                    }
                };
                LibraryCommand::AddExternal {
                    source_id,
                    name,
                    scope,
                    auto_update,
                }
            }
            LibrarySubcommand::SetScanPolicy { library_id, changes } => LibraryCommand::SetScanPolicy {
                library_id,
                network_mount: changes.network_mount,
                retention: changes.retention,
                basic_mode: changes.basic_mode,
                auto_watch: changes.auto_watch,
            },
            LibrarySubcommand::SetAutoUpdate { library_id, enabled } => {
                LibraryCommand::SetAutoUpdate { library_id, enabled }
            }
            LibrarySubcommand::SetShared { library_id, enabled } => LibraryCommand::SetShared { library_id, enabled },
            LibrarySubcommand::Remove { library_id } => LibraryCommand::Remove { library_id },
            LibrarySubcommand::Scan { library_id, .. } => LibraryCommand::Scan { library_id },
            LibrarySubcommand::ScanAll => LibraryCommand::ScanAll,
            LibrarySubcommand::ScanStop {
                library_id,
                activity_id,
            } => LibraryCommand::ScanStop {
                library_id,
                activity_id,
            },
            LibrarySubcommand::ScanStatus { library_id, page } => LibraryCommand::ScanStatus {
                library_id,
                cursor: page.cursor,
                limit: page.limit,
            },
            LibrarySubcommand::ScanWait { library_id, .. } => LibraryCommand::ScanStatus {
                library_id: Some(library_id),
                cursor: None,
                limit: 50,
            },
            LibrarySubcommand::Tracks {
                library_id,
                cursor,
                limit,
            } => LibraryCommand::Tracks {
                library_id,
                cursor,
                limit,
            },
            LibrarySubcommand::Search {
                library_id,
                keyword,
                offset,
                limit,
            } => LibraryCommand::Search {
                library_id,
                keyword,
                offset,
                limit,
            },
        })
    }
}

fn parse_cursor(value: &str) -> Result<MusicCursor, String> {
    super::args::parse_page_cursor(value)
}

fn parse_library_cursor(value: &str) -> Result<LibraryCursor, String> {
    super::args::parse_page_cursor(value)
}
