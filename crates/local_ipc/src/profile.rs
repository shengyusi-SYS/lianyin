use std::path::PathBuf;

use clap::Args;

/// Process-local instance selection shared by the host and controller.
/// This option is resolved before IPC and is not a business command.
#[derive(Debug, Default, Args)]
pub struct ProfileArgs {
    /// Select this data directory; defaults to the existing application directory.
    #[arg(long, global = true, value_name = "DIR")]
    pub data_dir: Option<PathBuf>,
}
