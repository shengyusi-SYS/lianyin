use clap::{Args, Subcommand, ValueEnum};
use lianyin_local_ipc::contract::{CliError, CliErrorCode, UpdateChoice, UpdateCommand, UpdateDiffCursor};
use lianyin_share::structs::catalog_metadata::CatalogUpdateTarget;
use std::time::Duration;

use super::wait::WaitOptions;

#[derive(Debug, Args)]
#[command(
    after_help = "Examples:\n  lianyinctl update start --library-id <LOCAL-LIBRARY-ID>\n  lianyinctl update wait --library-id <LOCAL-LIBRARY-ID> --operation-id <OPERATION-ID>\n  lianyinctl update diff --library-id <LOCAL-LIBRARY-ID>\n  lianyinctl update decide --operation-id <OPERATION-ID> --revision <REVISION> --choice keep-local\n\nUse IDs and revision returned for this target. A decision applies to all remaining differences in this update. Local files use library scan/scan-status."
)]
pub(super) struct UpdateArgs {
    #[command(subcommand)]
    command: UpdateSubcommand,
}

#[derive(Debug, Subcommand)]
enum UpdateSubcommand {
    /// Start or join an external/subscribed catalog update. Local files use `library scan`.
    Start(TargetArgs),
    /// Read current update progress.
    Status(TargetArgs),
    /// Observe until completion or a decision is needed. Ctrl-C only stops observing.
    #[command(
        after_help = "Exit status: 0 complete; 4 needs a decision; 5 partial results or aborted;\n3 observation timed out/unavailable; 130 interrupted by Ctrl-C. Query errors keep their own exit status.\n\nIn JSON, ok=true means the status query succeeded. Inspect phase/counts/failure and the process exit status for the update result. "
    )]
    Wait {
        #[command(flatten)]
        target: TargetArgs,
        /// Observe this operation; otherwise bind to the first operation found.
        #[arg(long)]
        operation_id: Option<String>,
        /// Seconds to wait; background work continues after timeout.
        #[arg(long, default_value_t = 300, value_parser = clap::value_parser!(u32).range(1..))]
        timeout: u32,
    },
    /// Read one page of the current comparison before deciding.
    Diff {
        #[command(flatten)]
        target: TargetArgs,
        /// Cursor from Next page or JSON next_cursor.
        #[arg(long, value_parser = parse_cursor)]
        cursor: Option<UpdateDiffCursor>,
        #[arg(long, default_value_t = 50, value_parser = clap::value_parser!(u32).range(1..=2000))]
        limit: u32,
    },
    /// Apply a choice to this update's remaining differences; manual edits stay protected.
    Decide {
        #[arg(long)]
        operation_id: String,
        #[arg(long = "revision")]
        view_revision: u64,
        #[arg(long, value_enum)]
        choice: ChoiceArg,
    },
    /// Stop this operation, retaining changes already committed.
    Stop {
        #[arg(long)]
        operation_id: String,
    },
    /// Retry retained failed work. After a restart or expired operation, use `update start`.
    Retry {
        #[arg(long)]
        operation_id: String,
    },
}

#[derive(Debug, Args)]
#[group(required = true, multiple = false)]
struct TargetArgs {
    /// Local external root or subscribed library ID.
    #[arg(long)]
    library_id: Option<String>,
    /// Local subscribed musiclist ID.
    #[arg(long)]
    musiclist_id: Option<String>,
}

impl TargetArgs {
    fn into_target(self) -> Result<CatalogUpdateTarget, CliError> {
        match (self.library_id, self.musiclist_id) {
            (Some(id), None) => Ok(CatalogUpdateTarget::Library(id)),
            (None, Some(id)) => Ok(CatalogUpdateTarget::Musiclist(id)),
            _ => Err(CliError::new(
                CliErrorCode::InvalidArgument,
                "choose one library-id or musiclist-id",
            )),
        }
    }
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum ChoiceArg {
    AcceptSource,
    KeepLocal,
}

impl UpdateArgs {
    pub(super) fn wait_options(&self) -> Option<WaitOptions> {
        match &self.command {
            UpdateSubcommand::Wait {
                operation_id, timeout, ..
            } => Some(WaitOptions {
                timeout: Duration::from_secs(u64::from(*timeout)),
                expected_id: operation_id.clone(),
            }),
            _ => None,
        }
    }

    pub(super) fn into_command(self) -> Result<UpdateCommand, CliError> {
        Ok(match self.command {
            UpdateSubcommand::Start(target) => UpdateCommand::Start {
                target: target.into_target()?,
            },
            UpdateSubcommand::Status(target) | UpdateSubcommand::Wait { target, .. } => UpdateCommand::Status {
                target: target.into_target()?,
            },
            UpdateSubcommand::Diff { target, cursor, limit } => UpdateCommand::Diff {
                target: target.into_target()?,
                cursor,
                limit,
            },
            UpdateSubcommand::Decide {
                operation_id,
                view_revision,
                choice,
            } => UpdateCommand::Decide {
                operation_id,
                view_revision,
                choice: match choice {
                    ChoiceArg::AcceptSource => UpdateChoice::AcceptSource,
                    ChoiceArg::KeepLocal => UpdateChoice::KeepLocal,
                },
            },
            UpdateSubcommand::Stop { operation_id } => UpdateCommand::Stop { operation_id },
            UpdateSubcommand::Retry { operation_id } => UpdateCommand::Retry { operation_id },
        })
    }
}

fn parse_cursor(value: &str) -> Result<UpdateDiffCursor, String> {
    super::args::parse_page_cursor(value)
}
