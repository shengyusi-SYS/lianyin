use super::{
    account::AccountArgs,
    audio_output::OutputArgs,
    library::LibraryArgs,
    playback::{ControlCommand, PlaybackArgs},
    queue::QueueArgs,
    source::SourceArgs,
    subscription::SubscriptionArgs,
    update::UpdateArgs,
    zone::ZoneArgs,
};
use clap::{Args, Parser, Subcommand, ValueEnum};
use lianyin_local_ipc::contract::{
    AccessCommand, CliCommand, CliError, CliErrorCode, CollectionPage, ListenPort, NodeCommand, PairCommand,
    ServiceCommand, SettingsCommand, SetupCommand,
};
use lianyin_share::structs::bootstrap::SetupPermissionKind;
use lianyin_share::structs::settings::CatalogUpdatePolicy;

#[derive(Debug, Parser)]
#[command(
    name = "lianyinctl",
    version = lianyin_local_ipc::COMMAND_VERSION,
    about = "Manage Lianyin libraries, playback and sharing",
    after_help = "Start: lianyinctl setup\nLibraries: lianyinctl library add\nDevices: lianyinctl pair start\nPlay music: lianyinctl play\nDaily status: lianyinctl status\nMaintenance: lianyinctl service --help\n\nUse <group> <command> --help for options; --json for structured results."
)]
pub(super) struct Cli {
    #[command(flatten)]
    pub(super) profile: lianyin_local_ipc::profile::ProfileArgs,
    /// Write one structured JSON result and never prompt.
    #[arg(long, global = true)]
    pub(super) json: bool,
    /// Do not prompt for missing arguments, even on a terminal.
    #[arg(long, global = true)]
    pub(super) no_input: bool,
    /// Include IDs and detailed playback diagnostics.
    #[arg(long, global = true)]
    pub(super) details: bool,
    /// Submit without observing background tasks.
    #[arg(long, global = true)]
    pub(super) no_wait: bool,
    #[command(subcommand)]
    pub(super) group: Option<Group>,
}

impl Cli {
    pub(super) fn validate_wait(&self) -> Result<(), clap::Error> {
        // Clap checks subcommand conflicts before it propagates a global
        // --no-wait placed earlier in argv or inherited from the shell.
        let wait = match &self.group {
            Some(Group::Service(ServiceArgs {
                command: ServiceSubcommand::Stop { wait } | ServiceSubcommand::Restart { wait },
            })) => *wait,
            Some(Group::Library(args)) => args.wait_for_scan(),
            _ => false,
        };
        if self.no_wait && wait {
            return Err(clap::Error::raw(
                clap::error::ErrorKind::ArgumentConflict,
                "--wait and --no-wait cannot be combined",
            ));
        }
        Ok(())
    }

    pub(super) fn interactive(&self) -> bool {
        use std::io::IsTerminal;
        !self.json && !self.no_input && std::io::stdin().is_terminal() && std::io::stdout().is_terminal()
    }
}

#[derive(Debug, Subcommand)]
pub(super) enum Group {
    /// List subcommands or show the arguments of a command.
    Commands { path: Vec<String> },
    /// Inspect local and connected host capabilities.
    Capabilities,
    /// Keep an interactive terminal open for successive commands.
    Shell,
    /// Print a completion script for your shell.
    Completions { shell: clap_complete::Shell },
    #[command(flatten)]
    Control(ControlCommand),
    /// Play music and control the current or a specific region.
    Playback(PlaybackArgs),
    /// Browse and edit queues and their entries.
    Queue(QueueArgs),
    /// Manage audio outputs, settings and occupancy.
    Output(OutputArgs),
    /// Manage regions, their outputs and playback mode.
    Zone(ZoneArgs),
    /// Summarize this profile, host, libraries and current activity.
    Status,
    /// Choose and remember the CLI language.
    Language {
        #[arg(value_enum)]
        locale: Option<super::preferences::Locale>,
    },
    /// Check backend readiness, stop it, or adjust diagnostics.
    Service(ServiceArgs),
    /// Read terms and initialize a new instance.
    Setup(SetupArgs),
    /// Change name, network sharing and future update policy.
    Settings(SettingsArgs),
    /// Inspect active network settings or change saved preferences.
    #[command(subcommand)]
    Network(super::management::Network),
    /// Inspect storage, manage cache and set retention preferences.
    #[command(subcommand)]
    Storage(super::management::Storage),
    /// Manage and share audio sources.
    Resource {
        #[command(subcommand)]
        command: ResourceAction,
    },
    /// Save, check and browse WebDAV or Navidrome connections.
    Source(SourceArgs),
    /// Manage local and external libraries, scans and adopted tracks.
    Library(LibraryArgs),
    /// Find music, inspect files and lyrics, and change likes.
    #[command(subcommand)]
    Music(super::music::Music),
    /// Browse, edit, import or share saved playlists independently of the queue.
    #[command(subcommand)]
    Playlist(super::music::Playlist),
    /// Browse and subscribe to other Lianyin devices' shared libraries.
    Subscription(SubscriptionArgs),
    /// Start, observe and decide external or subscribed catalog updates.
    Update(UpdateArgs),
    /// Inspect this device and known peers, or connect using an address.
    Node(NodeArgs),
    /// Start, answer or cancel device pairing.
    Pair(PairArgs),
    /// Review access requests and manage device grants.
    Access(AccessArgs),
    /// Sign in and inspect account or device authorization.
    #[command(name = "account", alias = "commercial")]
    Commercial(AccountArgs),
}

#[derive(Clone, Debug, Args)]
pub(super) struct CollectionPageArgs {
    /// Continue after the previous response's next_cursor; keep the same scope.
    #[arg(long)]
    cursor: Option<String>,
    /// Maximum items per page.
    #[arg(long, default_value_t = 50, value_parser = clap::value_parser!(u32).range(1..=2000))]
    limit: u32,
}

#[derive(Debug, Subcommand)]
pub(super) enum ResourceAction {
    /// List local sources or those shared by a paired device.
    List {
        #[arg(long, hide = crate::LOCAL_PREVIEW)]
        from: Option<lianyin_share::EndpointId>,
    },
    /// Save an audio file or a station URL.
    Add {
        name: String,
        address: String,
        #[arg(long)]
        zone: Option<String>,
    },
    /// Share a saved source with authorized devices.
    Share {
        resource: String,
        /// Stop sharing this source.
        #[arg(long)]
        off: bool,
    },
    /// Remove a saved source.
    Remove { resource: String },
}

#[derive(Debug, Args)]
pub(super) struct TrackPageArgs {
    /// Start at this offset in the original order.
    #[arg(long, default_value_t = 0)]
    pub(super) offset: u32,
    /// Maximum items per page.
    #[arg(long, default_value_t = 50, value_parser = clap::value_parser!(u32).range(1..=2000))]
    pub(super) limit: u32,
}

impl CollectionPageArgs {
    pub(super) fn into_page(self) -> CollectionPage {
        CollectionPage {
            cursor: self.cursor,
            limit: self.limit,
        }
    }
}

#[derive(Debug, Args)]
#[command(
    after_help = "Examples:\n  lianyinctl service status\n  lianyinctl service retry --port auto\n  lianyinctl service log-level info\n  lianyinctl service stop\n\nRetry a failed startup in the running host. Use service start to start a stopped host."
)]
pub(super) struct ServiceArgs {
    #[command(subcommand)]
    pub(super) command: ServiceSubcommand,
}

#[derive(Debug, Subcommand)]
pub(super) enum ServiceSubcommand {
    /// Reuse the running host, otherwise prefer the desktop app for the default profile.
    Start {
        /// Start the desktop app.
        #[arg(long, conflicts_with = "headless")]
        gui: bool,
        /// Start the standalone backend or installed service.
        #[arg(long)]
        headless: bool,
    },
    /// Restart the current host in the same mode.
    Restart {
        /// Require the restarted host to reach ready or setup.
        #[arg(long)]
        wait: bool,
    },
    /// Read the actual startup/readiness/shutdown phase.
    Status,
    /// Stop this profile's host, including its GUI window; observe progress with status.
    Stop {
        /// Wait for the host process to exit and the profile lock to be released.
        #[arg(long)]
        wait: bool,
    },
    /// Retry a failed startup, optionally saving a different listen port first.
    Retry {
        /// Listen port (auto or 1–65535).
        #[arg(long)]
        port: Option<ListenPort>,
    },
    /// Read or change the backend log level for this run only.
    LogLevel {
        /// off, error, warn, info, debug or trace.
        level: Option<lianyin_logging::LogLevel>,
    },
}

#[derive(Debug, Args)]
#[command(
    after_help = "Examples:\n  lianyinctl settings status\n  lianyinctl settings set-name --name \"Music NAS\"\n  lianyinctl settings set-update-policy --policy ask\n\nUpdate policy changes affect future updates; an existing operation keeps its policy."
)]
pub(super) struct SettingsArgs {
    #[command(subcommand)]
    pub(super) command: SettingsSubcommand,
}

#[derive(Debug, Subcommand)]
pub(super) enum SettingsSubcommand {
    /// Show system audio capture or set its destination and enabled state.
    #[cfg(feature = "desktop-audio-routing")]
    Capture {
        #[arg(long, action = clap::ArgAction::Set)]
        enabled: Option<bool>,
        #[arg(long)]
        zone: Option<String>,
    },
    /// Show saved name, sharing/restart status and the default update policy.
    Status,
    /// Save this instance's display name.
    SetName {
        #[arg(long)]
        name: String,
    },
    /// Save network sharing preference; restart the backend to apply changes.
    SetSharing {
        #[arg(long, action = clap::ArgAction::Set)]
        enabled: bool,
    },
    /// Set the policy for future catalog updates; manual edits remain protected.
    SetUpdatePolicy {
        #[arg(long, value_enum)]
        policy: UpdatePolicyArg,
    },
    /// Choose whether future files overlay or replace the background.
    SetFileBehavior {
        #[arg(long, value_enum)]
        behavior: super::playback::InputBehavior,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub(super) enum UpdatePolicyArg {
    AcceptSource,
    KeepLocal,
    Ask,
}

#[derive(Debug, Args)]
#[command(
    after_help = "Run lianyinctl setup for the interactive wizard.\nAutomation can use status, set-name, set-sharing, set-permission, terms and complete.\nUse settings for later changes."
)]
pub(super) struct SetupArgs {
    #[command(subcommand)]
    pub(super) command: Option<SetupSubcommand>,
}

#[derive(Debug, Subcommand)]
pub(super) enum SetupSubcommand {
    /// Read first-activation choices and saved setup progress.
    Status,
    /// Save a permission choice for this device.
    SetPermission {
        #[arg(long, value_enum)]
        kind: PermissionKind,
        #[arg(long = "allow", action = clap::ArgAction::Set)]
        allowed: bool,
    },
    /// Set this instance's display name before activation.
    SetName {
        #[arg(long)]
        name: String,
    },
    /// Choose whether to enable network sharing when this instance activates.
    SetSharing {
        #[arg(long, action = clap::ArgAction::Set)]
        enabled: bool,
    },
    /// Read bundled terms offline; no running backend or account is required.
    Terms {
        #[arg(long, value_parser = ["en", "zh-cn", "zh-CN"])]
        language: Option<String>,
    },
    /// Finish setup after reading `setup terms` and explicitly accepting its version.
    Complete {
        #[arg(long = "accept-license")]
        accepted_license_version: Option<String>,
    },
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub(super) enum PermissionKind {
    LocalNetwork,
    MediaNotifications,
    Storage,
}

impl From<PermissionKind> for SetupPermissionKind {
    fn from(kind: PermissionKind) -> Self {
        match kind {
            PermissionKind::LocalNetwork => Self::LocalNetwork,
            PermissionKind::MediaNotifications => Self::MediaNotifications,
            PermissionKind::Storage => Self::Storage,
        }
    }
}

#[derive(Debug, Args)]
#[command(
    after_help = "Examples:\n  lianyinctl node discover\n  lianyinctl node identity\n  lianyinctl node list\n  lianyinctl node connect --address <ADDRESS>\n\nUse account activate --via <HELPER-ID> to request activation. After activation, connect and choose pairing or access request."
)]
pub(super) struct NodeArgs {
    #[command(subcommand)]
    pub(super) command: NodeSubcommand,
}

#[derive(Debug, Args)]
pub(super) struct Peer {
    #[arg(long)]
    endpoint_id: String,
}

#[derive(Debug, Subcommand)]
pub(super) enum NodeSubcommand {
    /// Show the local addresses available for pairing.
    Addresses,
    /// Retry a saved address for an offline device.
    Probe(Peer),
    /// Set a local nickname. Pass an empty string to remove it.
    Nickname {
        #[arg(long)]
        endpoint_id: String,
        #[arg(long)]
        name: String,
    },
    /// Block a device. This also unpairs a bound device.
    Block(Peer),
    /// Return a blocked device to unknown status, without restoring grants.
    Unblock(Peer),
    /// Remove one saved direct address from a peer.
    RemoveAddress {
        #[arg(long)]
        endpoint_id: String,
        #[arg(long)]
        host: String,
        #[arg(long)]
        port: std::num::NonZeroU16,
    },
    /// Discover nearby devices, including before this device is activated.
    Discover(CollectionPageArgs),
    /// Show this instance's public key, display name and device type.
    Identity,
    /// List known peers and their current relationship state.
    List(CollectionPageArgs),
    /// Connect using host:port or [IPv6]:port.
    Connect {
        #[arg(long)]
        address: String,
    },
}

#[derive(Debug, Args)]
#[command(
    after_help = "Start on either device. On both devices, run access pending to see the code and confirm only if the codes match."
)]
pub(super) struct PairArgs {
    #[command(subcommand)]
    pub(super) command: PairSubcommand,
}

#[derive(Debug, Args)]
pub(super) struct PairSessionArgs {
    #[arg(long)]
    pub(super) endpoint_id: String,
    #[arg(long)]
    pub(super) request_id: String,
    #[arg(long)]
    pub(super) session_id: String,
}

#[derive(Debug, Subcommand)]
pub(super) enum PairSubcommand {
    /// Start pairing with a device.
    Start {
        #[arg(long)]
        endpoint_id: Option<String>,
    },
    /// Confirm that the two devices show the same code.
    Confirm(PairSessionArgs),
    /// Continue the same attempt without recording confirmation.
    Continue(PairSessionArgs),
    /// Read the result of the exact pairing attempt.
    Status(PairSessionArgs),
    /// Cancel the specified pairing attempt.
    Cancel(PairSessionArgs),
}

#[derive(Debug, Args)]
#[command(
    after_help = "Examples:\n  lianyinctl access pending\n  lianyinctl access approve --request-id <REQUEST-ID> --role library --relation friend\n  lianyinctl access reject --request-id <REQUEST-ID>\n  lianyinctl access revoke --endpoint-id <PEER-ID>\n\nChoose the role and relationship that match the intended access."
)]
pub(super) struct AccessArgs {
    #[command(subcommand)]
    pub(super) command: AccessSubcommand,
}

#[derive(Debug, Args)]
pub(super) struct Grant {
    #[arg(long, value_parser = ["full", "library", "player"])]
    role: String,
    #[arg(long, value_parser = ["family", "friend", "guest", "custom"])]
    relation: String,
    /// Grant a comma-separated list such as audio-source-read.
    #[arg(long = "permissions", visible_alias = "permissions-bits", value_parser = permissions_bits)]
    permissions_bits: Option<u64>,
}

#[derive(Debug, Subcommand)]
pub(super) enum AccessSubcommand {
    /// Withdraw an outgoing request still awaiting a decision.
    Cancel {
        #[arg(long)]
        endpoint_id: String,
        #[arg(long)]
        request_id: String,
    },
    /// Give up the access granted to this device by a peer.
    Relinquish(Peer),
    /// Replace our existing grant to a peer with a role, relationship and optional permissions.
    Update {
        #[arg(long)]
        endpoint_id: String,
        #[command(flatten)]
        grant: Grant,
    },
    /// Ask a device to grant access for the chosen role and relationship.
    Request {
        #[arg(long)]
        endpoint_id: String,
        #[arg(long, value_parser = ["full", "library", "player"])]
        role: String,
        #[arg(long, value_parser = ["family", "friend", "guest", "custom"])]
        relation: String,
        #[arg(long)]
        message: Option<String>,
    },
    /// List requests awaiting a decision.
    Pending(CollectionPageArgs),
    /// Grant the chosen role and relationship for one pending request.
    Approve {
        #[arg(long)]
        request_id: String,
        #[command(flatten)]
        grant: Grant,
    },
    /// Reject one pending request.
    Reject {
        #[arg(long)]
        request_id: String,
    },
    /// Revoke an existing peer's access.
    Revoke {
        #[arg(long)]
        endpoint_id: String,
    },
}

pub(super) fn to_contract(
    group: Option<Group>,
    locale: super::preferences::Locale,
    interactive: bool,
) -> Result<CliCommand, CliError> {
    let missing = || {
        CliError::new(
            CliErrorCode::InvalidArgument,
            "choose a command or run interactive setup",
        )
    };
    Ok(match group.ok_or_else(missing)? {
        Group::Shell
        | Group::Commands { .. }
        | Group::Capabilities
        | Group::Completions { .. }
        | Group::Status
        | Group::Language { .. } => {
            return Err(CliError::new(
                CliErrorCode::InvalidArgument,
                "this command runs in the controller",
            ));
        }
        Group::Control(command) => CliCommand::Playback(command.into_command(locale)?),
        Group::Playback(args) => CliCommand::Playback(args.into_command(locale)?),
        Group::Queue(args) => CliCommand::Queue(args.into_command(locale)?),
        Group::Resource { command } => {
            use lianyin_local_ipc::contract::ResourceCommand;
            use lianyin_share::structs::audio_input::AudioSourceLocation;
            CliCommand::Resource(match command {
                ResourceAction::List { from } => ResourceCommand::List { from },
                ResourceAction::Add { name, address, zone } => {
                    let location = if address.contains("://") {
                        AudioSourceLocation::Url { url: address }
                    } else {
                        let path = std::path::absolute(address)
                            .map_err(|error| CliError::new(CliErrorCode::InvalidArgument, error.to_string()))?;
                        AudioSourceLocation::File {
                            path: path.to_string_lossy().into_owned(),
                        }
                    };
                    ResourceCommand::Add { name, location, zone }
                }
                ResourceAction::Share { resource, off } => ResourceCommand::Share {
                    resource,
                    published: !off,
                },
                ResourceAction::Remove { resource } => ResourceCommand::Remove { resource },
            })
        }
        Group::Source(args) => CliCommand::Source(args.into_command(locale, interactive)?),
        Group::Output(args) => CliCommand::Output(args.into_command(locale)?),
        Group::Zone(args) => CliCommand::Zone(args.into_command(locale)?),
        Group::Settings(args) => CliCommand::Settings(match args.command {
            SettingsSubcommand::Status => SettingsCommand::Status,
            SettingsSubcommand::SetName { name } => SettingsCommand::SetName { name },
            #[cfg(feature = "desktop-audio-routing")]
            SettingsSubcommand::Capture { enabled, zone } => SettingsCommand::Capture { enabled, zone },
            SettingsSubcommand::SetSharing { enabled } => SettingsCommand::SetSharing { enabled },
            SettingsSubcommand::SetUpdatePolicy { policy } => SettingsCommand::SetUpdatePolicy {
                policy: match policy {
                    UpdatePolicyArg::AcceptSource => CatalogUpdatePolicy::AcceptSource,
                    UpdatePolicyArg::KeepLocal => CatalogUpdatePolicy::KeepLocal,
                    UpdatePolicyArg::Ask => CatalogUpdatePolicy::Ask,
                },
            },
            SettingsSubcommand::SetFileBehavior { behavior } => SettingsCommand::SetFileBehavior {
                behavior: behavior.into(),
            },
        }),
        Group::Service(args) => CliCommand::Service(match args.command {
            ServiceSubcommand::Start { .. } | ServiceSubcommand::Restart { .. } => return Err(missing()),
            ServiceSubcommand::Status => ServiceCommand::Status,
            ServiceSubcommand::Stop { .. } => ServiceCommand::Stop,
            ServiceSubcommand::Retry { port } => ServiceCommand::Retry { port },
            ServiceSubcommand::LogLevel { level } => ServiceCommand::LogLevel { level },
        }),
        Group::Setup(args) => CliCommand::Setup(match args.command.ok_or_else(missing)? {
            SetupSubcommand::Status => SetupCommand::Status,
            SetupSubcommand::SetPermission { kind, allowed } => SetupCommand::SetPermission {
                kind: kind.into(),
                allowed,
            },
            SetupSubcommand::SetName { name } => SetupCommand::SetName { name },
            SetupSubcommand::SetSharing { enabled } => SetupCommand::SetSharing { enabled },
            SetupSubcommand::Complete {
                accepted_license_version,
            } => SetupCommand::Complete {
                accepted_license_version,
            },
            SetupSubcommand::Terms { .. } => {
                return Err(CliError::new(CliErrorCode::InvalidArgument, "terms is a local command"));
            }
        }),
        Group::Network(args) => CliCommand::Network(args.into_command()),
        Group::Storage(args) => CliCommand::Storage(args.into_command()),
        Group::Music(args) => args.into_command(),
        Group::Playlist(args) => args.into_command()?,
        Group::Library(args) => CliCommand::Library(args.into_command()?),
        Group::Subscription(args) => CliCommand::Subscription(args.into_command()),
        Group::Update(args) => CliCommand::Update(args.into_command()?),
        Group::Node(args) => CliCommand::Node(match args.command {
            NodeSubcommand::Addresses => NodeCommand::Addresses,
            NodeSubcommand::Probe(Peer { endpoint_id }) => NodeCommand::Probe { endpoint_id },
            NodeSubcommand::Nickname { endpoint_id, name } => NodeCommand::Nickname { endpoint_id, name },
            NodeSubcommand::Block(Peer { endpoint_id }) => NodeCommand::Block { endpoint_id },
            NodeSubcommand::Unblock(Peer { endpoint_id }) => NodeCommand::Unblock { endpoint_id },
            NodeSubcommand::RemoveAddress {
                endpoint_id,
                host,
                port,
            } => NodeCommand::RemoveAddress {
                endpoint_id,
                host,
                port,
            },
            NodeSubcommand::Identity => NodeCommand::Identity,
            NodeSubcommand::Discover(page) => NodeCommand::Discover(page.into_page()),
            NodeSubcommand::List(page) => NodeCommand::List(page.into_page()),
            NodeSubcommand::Connect { address } => NodeCommand::Connect { address },
        }),
        Group::Pair(args) => CliCommand::Pair(match args.command {
            PairSubcommand::Start { endpoint_id } => PairCommand::Start {
                endpoint_id: endpoint_id.ok_or_else(|| {
                    CliError::new(
                        CliErrorCode::InvalidArgument,
                        "provide --endpoint-id or use interactive pair start",
                    )
                })?,
            },
            PairSubcommand::Confirm(PairSessionArgs {
                endpoint_id,
                request_id,
                session_id,
            }) => PairCommand::Confirm {
                endpoint_id,
                request_id,
                session_id,
            },
            PairSubcommand::Continue(PairSessionArgs {
                endpoint_id,
                request_id,
                session_id,
            }) => PairCommand::Continue {
                endpoint_id,
                request_id,
                session_id,
            },
            PairSubcommand::Status(PairSessionArgs {
                endpoint_id,
                request_id,
                session_id,
            }) => PairCommand::Status {
                endpoint_id,
                request_id,
                session_id,
            },
            PairSubcommand::Cancel(PairSessionArgs {
                endpoint_id,
                request_id,
                session_id,
            }) => PairCommand::Cancel {
                endpoint_id,
                request_id,
                session_id,
            },
        }),
        Group::Access(args) => CliCommand::Access(match args.command {
            AccessSubcommand::Pending(page) => AccessCommand::Pending(page.into_page()),
            AccessSubcommand::Request {
                endpoint_id,
                role,
                relation,
                message,
            } => AccessCommand::Request {
                endpoint_id,
                role,
                relation,
                message,
            },
            AccessSubcommand::Cancel {
                endpoint_id,
                request_id,
            } => AccessCommand::Cancel {
                endpoint_id,
                request_id,
            },
            AccessSubcommand::Relinquish(Peer { endpoint_id }) => AccessCommand::Relinquish { endpoint_id },
            AccessSubcommand::Update {
                endpoint_id,
                grant:
                    Grant {
                        role,
                        relation,
                        permissions_bits,
                    },
            } => AccessCommand::Update {
                endpoint_id,
                role,
                relation,
                permissions_bits,
            },
            AccessSubcommand::Approve {
                request_id,
                grant:
                    Grant {
                        role,
                        relation,
                        permissions_bits,
                    },
            } => AccessCommand::Approve {
                request_id,
                role,
                relation,
                permissions_bits,
            },
            AccessSubcommand::Reject { request_id } => AccessCommand::Reject { request_id },
            AccessSubcommand::Revoke { endpoint_id } => AccessCommand::Revoke { endpoint_id },
        }),
        Group::Commercial(args) => CliCommand::Commercial(args.into_command()),
    })
}

fn permissions_bits(value: &str) -> Result<u64, String> {
    use lianyin_share::structs::permission::Permissions;
    if let Ok(bits) = value.parse::<u64>() {
        return Ok(bits);
    }
    value.split(',').try_fold(0, |bits, entry| {
        let key = entry.trim().replace('-', "_").to_ascii_uppercase();
        Permissions::from_name(&key)
            .map(|p| bits | p.bits())
            .ok_or_else(|| format!("Unknown permission: {entry}"))
    })
}

pub(super) fn parse_page_cursor<T: serde::de::DeserializeOwned>(value: &str) -> Result<T, String> {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    let bytes = if let Some(token) = value.strip_prefix("page:") {
        URL_SAFE_NO_PAD
            .decode(token)
            .map_err(|error| format!("invalid page cursor: {error}"))?
    } else {
        value.as_bytes().to_vec()
    };
    serde_json::from_slice(&bytes).map_err(|error| format!("use the cursor from the previous page: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automation_distinguishes_reads_from_writes_including_import_drafts() {
        for (args, mutation) in [
            ("network status", false),
            ("network set --congestion bbr3 --port auto", true),
            ("storage status", false),
            ("storage clear audio", true),
            ("music search sunrise", false),
            ("music like 00000000-0000-0000-0000-000000000001", true),
            ("playlist tracks list-1", false),
            ("playlist import demo.m3u8", true),
            ("playlist sync list-1", true),
        ] {
            let cli = Cli::try_parse_from(std::iter::once("ly").chain(args.split_whitespace())).unwrap();
            let command = to_contract(cli.group, Default::default(), false).unwrap();
            assert_eq!(command.is_mutation(), mutation, "{args}");
        }
    }

    #[test]
    fn automated_commands_can_opt_out_of_prompts_and_wait_for_real_completion() {
        for args in [
            &["--no-input", "play"][..],
            &["commands", "library", "scan", "--json"],
            &["capabilities", "--json"],
            &["shell"],
            &["service", "stop", "--wait"],
            &["service", "restart", "--wait"],
            &["library", "scan", "--library-id", "lib", "--json", "--wait"],
        ] {
            Cli::try_parse_from(std::iter::once("ly").chain(args.iter().copied())).unwrap();
        }
        let parsed = Cli::try_parse_from(["ly", "--no-wait", "service", "stop", "--wait"]);
        assert!(parsed.and_then(|cli| cli.validate_wait()).is_err());
    }
}
