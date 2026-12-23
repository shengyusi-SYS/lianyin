use super::args::CollectionPageArgs;
use clap::{Args, Subcommand};
use lianyin_local_ipc::contract::SubscriptionCommand;

#[derive(Debug, Args)]
#[command(
    after_help = "Examples:\n  lianyinctl subscription browse --endpoint-id <PEER-ID>\n  lianyinctl subscription browse --endpoint-id <PEER-ID> --parent <REMOTE-LIBRARY-ID>\n  lianyinctl subscription add --endpoint-id <PEER-ID> --library-id <REMOTE-LIBRARY-ID>\n  lianyinctl update status --library-id <RETURNED-LOCAL-LIBRARY-ID>\n\nBrowse/add select a remote library; update/remove use the returned local library ID. Empty and failed peers are reported separately."
)]
pub(super) struct SubscriptionArgs {
    #[command(subcommand)]
    command: SubscriptionSubcommand,
}

#[derive(Debug, Subcommand)]
enum SubscriptionSubcommand {
    /// Browse shared roots, or the immediate children of one remote library.
    Browse {
        #[arg(long)]
        endpoint_id: Option<String>,
        #[arg(long = "parent", requires = "endpoint_id")]
        parent_id: Option<String>,
        #[command(flatten)]
        page: CollectionPageArgs,
    },
    /// Subscribe to a selected remote root or child; repeat calls reuse the local library.
    Add {
        #[arg(long)]
        endpoint_id: String,
        #[arg(long)]
        library_id: String,
    },
    /// Remove a local subscription, retaining adopted catalog records and list references.
    Remove {
        #[arg(long)]
        library_id: String,
    },
}

impl SubscriptionArgs {
    pub(super) fn into_command(self) -> SubscriptionCommand {
        match self.command {
            SubscriptionSubcommand::Browse {
                endpoint_id,
                parent_id,
                page,
            } => SubscriptionCommand::Browse {
                endpoint_id,
                parent_id,
                page: page.into_page(),
            },
            SubscriptionSubcommand::Add {
                endpoint_id,
                library_id,
            } => SubscriptionCommand::Add {
                endpoint_id,
                library_id,
            },
            SubscriptionSubcommand::Remove { library_id } => SubscriptionCommand::Remove { library_id },
        }
    }
}
