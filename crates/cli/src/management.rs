//! One syntax for GUI and headless hosts. The owner decides what is available.
use clap::{ArgAction, Args, Subcommand, ValueEnum};
use lianyin_local_ipc::contract::{NetworkCommand, StorageCommand};
use lianyin_share::structs::{
    invoke::SetNetworkPreferencesInvoke,
    settings::{CongestionControl, ListenPort},
};

#[derive(Debug, Subcommand)]
pub(super) enum Network {
    /// Compare the saved preferences with the active endpoint and relay.
    Status,
    /// Save any combination of preferences in a single update.
    Set(NetworkChanges),
}
#[derive(Debug, Args)]
#[group(required = true, multiple = true)]
pub(super) struct NetworkChanges {
    /// Enable network services after restart.
    #[arg(long, action=ArgAction::Set)]
    enabled: Option<bool>,
    /// Listen port after restart (auto or 1–65535).
    #[arg(long)]
    port: Option<ListenPort>,
    /// Enable cross-network discovery and NAT traversal after restart.
    #[arg(long, action=ArgAction::Set)]
    nat: Option<bool>,
    /// Local sender congestion control after restart.
    #[arg(long, value_enum)]
    congestion: Option<Algorithm>,
    /// Use saved IP addresses for future probes.
    #[arg(long, action=ArgAction::Set)]
    ip_history_probe: Option<bool>,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum Algorithm {
    Cubic,
    Bbr3,
}

impl Network {
    pub(super) fn into_command(self) -> NetworkCommand {
        match self {
            Self::Status => NetworkCommand::Status,
            Self::Set(args) => NetworkCommand::Set(SetNetworkPreferencesInvoke {
                enabled: args.enabled,
                port: args.port,
                nat: args.nat,
                ip_history_probe: args.ip_history_probe,
                congestion: args.congestion.map(|c| match c {
                    Algorithm::Cubic => CongestionControl::Cubic,
                    Algorithm::Bbr3 => CongestionControl::Bbr3,
                }),
            }),
        }
    }
}

#[derive(Debug, Subcommand)]
pub(super) enum Storage {
    /// Show music, database and cache statistics and retention preferences.
    Status,
    /// Clear eligible files. Active files and main library audio are kept.
    Clear {
        #[arg(value_enum)]
        cache: Cache,
    },
    /// Save preferences for auxiliary files and covers.
    Set(AuxiliaryChanges),
    /// Choose how the host retains network audio (direct, cache, save).
    Retention {
        retention: lianyin_share::structs::settings::AudioRetention,
    },
    /// Legacy alias for retention save (true) or cache (false).
    Solidify {
        #[arg(action=ArgAction::Set)]
        enabled: bool,
    },
}
#[derive(Clone, Copy, Debug, ValueEnum)]
pub(super) enum Cache {
    Audio,
    Covers,
}
#[derive(Debug, Args)]
#[group(required = true, multiple = true)]
pub(super) struct AuxiliaryChanges {
    #[arg(long,action=ArgAction::Set)]
    automatic_fetch: Option<bool>,
    #[arg(long,action=ArgAction::Set)]
    retain_covers: Option<bool>,
}
impl Storage {
    pub(super) fn into_command(self) -> StorageCommand {
        match self {
            Self::Status => StorageCommand::Status,
            Self::Clear { cache: Cache::Audio } => StorageCommand::ClearAudio,
            Self::Clear { cache: Cache::Covers } => StorageCommand::ClearCovers,
            Self::Set(changes) => StorageCommand::Set {
                automatic_fetch: changes.automatic_fetch,
                retain_covers: changes.retain_covers,
            },
            Self::Retention { retention } => StorageCommand::Retention { retention },
            Self::Solidify { enabled } => StorageCommand::Solidify { enabled },
        }
    }
}
