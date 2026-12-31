use clap::{Args, Subcommand, ValueEnum};
use lianyin_local_ipc::contract::{CliError, CliErrorCode, ZoneCommand};
use lianyin_share::{
    EndpointId,
    structs::{
        audio_input::ZoneLatencyLimit,
        permission::Permissions,
        player_state::{ZoneChannelChanges, ZoneSourcePreference, ZoneTransportPreference},
        zone_control::{ZoneCapabilities, ZoneTarget},
    },
};
use uuid::Uuid;

use super::{args::CollectionPageArgs, preferences::Locale};

#[derive(Debug, Args)]
pub(super) struct ZoneArgs {
    #[command(subcommand)]
    pub(super) command: ZoneSubcommand,
}

#[derive(Debug, Subcommand)]
pub(super) enum ZoneSubcommand {
    /// List regions and the current selection.
    List(CollectionPageArgs),
    /// Create a region; omit --output to choose outputs interactively.
    Create {
        name: String,
        #[arg(long = "output")]
        device_ids: Vec<String>,
    },
    /// Rename a region by name or ID.
    Rename { zone: String, name: String },
    /// Delete a region by name or ID.
    Delete { zone: String },
    /// Select the region used by normal playback controls.
    Select {
        zone: Option<String>,
        #[arg(long)]
        host: Option<EndpointId>,
    },
    /// List joinable Zones on the local or specified paired host.
    Directory {
        #[arg(long)]
        host: Option<EndpointId>,
        #[command(flatten)]
        page: CollectionPageArgs,
    },
    /// List memberships retained by this backend.
    Joined(CollectionPageArgs),
    /// Read a Zone's members and requests without changing selection.
    Details(ZoneTargetArgs),
    /// Request membership of a Zone on a paired host.
    Join(ZoneTargetArgs),
    /// Invite a device to a locally hosted Zone. Default: view only.
    Invite {
        /// Resend this outstanding invitation without changing its grant.
        #[arg(long, conflicts_with = "allow")]
        retry: Option<Uuid>,
        #[command(flatten)]
        target: ZoneTargetArgs,
        #[arg(long)]
        client: EndpointId,
        #[arg(long, value_enum)]
        allow: Vec<ZoneCapabilityArg>,
    },
    /// Show this host's automatic membership choices for a peer.
    PeerPolicy { peer: EndpointId },
    /// Replace both choices. Omitted flags are off. --allow applies to automatic approvals.
    SetPeerPolicy {
        peer: EndpointId,
        #[arg(long)]
        auto_accept: bool,
        #[arg(long)]
        auto_approve: bool,
        #[arg(long, value_enum, requires = "auto_approve")]
        allow: Vec<ZoneCapabilityArg>,
    },
    /// Query the original join request; never submit a replacement request.
    JoinStatus {
        #[command(flatten)]
        target: ZoneTargetArgs,
        #[arg(long)]
        request_id: Uuid,
    },
    /// Approve or decline the exact Zone membership request.
    RespondJoin {
        #[arg(long, value_enum)]
        allow: Vec<ZoneCapabilityArg>,
        #[command(flatten)]
        target: ZoneTargetArgs,
        #[arg(long)]
        request_id: Uuid,
        #[arg(long, action=clap::ArgAction::Set)]
        accept: bool,
    },
    CancelJoin {
        #[command(flatten)]
        target: ZoneTargetArgs,
        #[arg(long)]
        request_id: Uuid,
    },
    /// List pending Zone membership requests (separate from output occupancy).
    Pending(CollectionPageArgs),
    /// Replace member actions; omit --allow to retain view-only membership.
    Capabilities {
        #[command(flatten)]
        target: ZoneTargetArgs,
        #[arg(long)]
        client: EndpointId,
        #[arg(long)]
        membership_id: Uuid,
        #[arg(long, value_enum)]
        allow: Vec<ZoneCapabilityArg>,
    },
    RemoveMember {
        #[command(flatten)]
        target: ZoneTargetArgs,
        #[arg(long)]
        client: EndpointId,
        #[arg(long)]
        membership_id: Uuid,
    },
    Leave {
        #[command(flatten)]
        target: ZoneTargetArgs,
        #[arg(long)]
        membership_id: Uuid,
    },
    /// Add an output to a region.
    AddOutput {
        zone: String,
        device_id: Option<String>,
        /// Allow the client providing this output to view this region for this addition.
        #[arg(long)]
        allow_provider_view: bool,
    },
    /// Remove an output from a region.
    RemoveOutput { zone: String, device_id: Option<String> },
    /// Choose files for the next track at the region host.
    SetSource {
        zone: String,
        #[arg(value_enum)]
        preference: SourceArg,
    },
    /// Map region channels to speaker inputs on this host.
    SetChannels {
        zone: String,
        /// Output IDs to numbered inputs, e.g. '{"desk":{"1":["L"],"2":["L"]}}'. Use null for automatic.
        #[arg(value_name = "JSON", value_parser = parse_channel_changes)]
        changes: ZoneChannelChanges,
    },
    /// Choose how the region receives its audio.
    SetTransport {
        zone: String,
        #[arg(value_enum)]
        preference: TransportArg,
    },
    /// Set background volume during overlays or the source-to-output latency limit.
    SetMixing {
        zone: String,
        #[arg(long, required_unless_present = "latency_limit", value_parser = clap::value_parser!(u8).range(0..=100))]
        background_percent: Option<u8>,
        /// Maximum source-to-output delay in milliseconds, or auto.
        #[arg(long, value_name = "MS|auto", value_parser = parse_latency_limit)]
        latency_limit: Option<ZoneLatencyLimit>,
    },
}

fn parse_latency_limit(value: &str) -> Result<ZoneLatencyLimit, String> {
    if value.eq_ignore_ascii_case("auto") {
        return Ok(ZoneLatencyLimit::Auto);
    }
    value
        .parse()
        .map(ZoneLatencyLimit::Milliseconds)
        .map_err(|_| "Expected auto or a positive number of milliseconds".into())
}

#[derive(Debug, Args)]
pub(super) struct ZoneTargetArgs {
    /// Exact Zone ID returned by directory, joined or list.
    zone: String,
    /// Hosting endpoint identity; required even when the Zone ID looks unique.
    #[arg(long)]
    host: EndpointId,
}
fn capabilities(allow: Vec<ZoneCapabilityArg>) -> Result<ZoneCapabilities, CliError> {
    ZoneCapabilities::try_from(allow.into_iter().fold(Permissions::empty(), |permissions, action| {
        permissions | action.permission()
    }))
    .map_err(|error| CliError::new(CliErrorCode::InvalidArgument, error.to_string()))
}

impl ZoneTargetArgs {
    fn into_target(self) -> ZoneTarget {
        ZoneTarget {
            zone_id: self.zone,
            host_endpoint_id: self.host,
        }
    }
}
#[derive(Debug, Clone, Copy, ValueEnum)]
pub(super) enum ZoneCapabilityArg {
    Transport,
    Volume,
    Seek,
    QueueEdit,
    Overlay,
}
impl ZoneCapabilityArg {
    fn permission(self) -> Permissions {
        match self {
            Self::Transport => Permissions::ZONE_TRANSPORT,
            Self::Volume => Permissions::ZONE_VOLUME,
            Self::Seek => Permissions::ZONE_SEEK,
            Self::QueueEdit => Permissions::ZONE_QUEUE_EDIT,
            Self::Overlay => Permissions::ZONE_OVERLAY,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub(super) enum TransportArg {
    Raw,
    Pcm,
    Opus,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub(super) enum SourceArg {
    HostLocalFirst,
    QualityFirst,
}

impl ZoneArgs {
    pub(super) fn create(name: String) -> Self {
        Self {
            command: ZoneSubcommand::Create {
                name,
                device_ids: Vec::new(),
            },
        }
    }

    pub(super) fn needs_selection(&self) -> bool {
        matches!(
            &self.command,
            ZoneSubcommand::Select { .. }
                | ZoneSubcommand::AddOutput { device_id: None, .. }
                | ZoneSubcommand::RemoveOutput { device_id: None, .. }
        ) || matches!(&self.command, ZoneSubcommand::Create { device_ids, .. } if device_ids.is_empty())
    }

    pub(super) fn needs_host(&self) -> bool {
        self.needs_selection() && !matches!(&self.command, ZoneSubcommand::Select { zone: Some(_), .. })
    }

    pub(super) fn into_command(self, locale: Locale) -> Result<ZoneCommand, CliError> {
        Ok(match self.command {
            ZoneSubcommand::List(page) => ZoneCommand::List(page.into_page()),
            ZoneSubcommand::Directory { host, page } => ZoneCommand::Directory {
                host,
                page: page.into_page(),
            },
            ZoneSubcommand::Joined(page) => ZoneCommand::Joined(page.into_page()),
            ZoneSubcommand::Pending(page) => ZoneCommand::Pending(page.into_page()),
            ZoneSubcommand::Details(target) => ZoneCommand::Details {
                target: target.into_target(),
            },
            ZoneSubcommand::Join(target) => ZoneCommand::Join {
                target: target.into_target(),
            },
            ZoneSubcommand::Invite {
                target,
                client,
                allow,
                retry,
            } => ZoneCommand::Invite {
                retry_request_id: retry,
                target: target.into_target(),
                client_endpoint_id: client,
                initial_capabilities: capabilities(allow)?,
            },
            ZoneSubcommand::PeerPolicy { peer } => ZoneCommand::PeerPolicy { peer },
            ZoneSubcommand::SetPeerPolicy {
                peer,
                auto_accept,
                auto_approve,
                allow,
            } => ZoneCommand::SetPeerPolicy {
                peer,
                policy: lianyin_share::structs::zone_control::ZonePeerPolicy {
                    auto_accept,
                    auto_approve,
                    initial_capabilities: capabilities(allow)?,
                },
            },
            ZoneSubcommand::JoinStatus { target, request_id } => ZoneCommand::JoinStatus {
                target: target.into_target(),
                request_id,
            },
            ZoneSubcommand::RespondJoin {
                allow,
                target,
                request_id,
                accept,
            } => ZoneCommand::RespondJoin {
                initial_capabilities: capabilities(allow)?,
                target: target.into_target(),
                request_id,
                accept,
            },
            ZoneSubcommand::CancelJoin { target, request_id } => ZoneCommand::CancelJoin {
                target: target.into_target(),
                request_id,
            },
            ZoneSubcommand::Capabilities {
                target,
                client,
                membership_id,
                allow,
            } => ZoneCommand::Capabilities {
                target: target.into_target(),
                client_endpoint_id: client,
                membership_id,
                capabilities: capabilities(allow)?,
            },
            ZoneSubcommand::RemoveMember {
                target,
                client,
                membership_id,
            } => ZoneCommand::RemoveMember {
                target: target.into_target(),
                client_endpoint_id: client,
                membership_id,
            },
            ZoneSubcommand::Leave { target, membership_id } => ZoneCommand::Leave {
                target: target.into_target(),
                membership_id,
            },
            ZoneSubcommand::Create { name, device_ids } => ZoneCommand::Create { name, device_ids },
            ZoneSubcommand::Rename { zone, name } => ZoneCommand::Rename { zone, name },
            ZoneSubcommand::Delete { zone } => ZoneCommand::Delete { zone },
            ZoneSubcommand::Select { zone, host } => ZoneCommand::Select {
                host,
                zone: zone.ok_or_else(|| {
                    CliError::new(
                        CliErrorCode::InvalidArgument,
                        locale.text(
                            "Specify a region name or ID; use zone list.",
                            "请指定区域名称或 ID；可用 zone list 查看。",
                        ),
                    )
                })?,
            },
            ZoneSubcommand::AddOutput {
                zone,
                device_id,
                allow_provider_view,
            } => ZoneCommand::AddOutput {
                allow_provider_view,
                zone,
                device_id: required_output(device_id, locale)?,
            },
            ZoneSubcommand::RemoveOutput { zone, device_id } => ZoneCommand::RemoveOutput {
                zone,
                device_id: required_output(device_id, locale)?,
            },
            ZoneSubcommand::SetSource { zone, preference } => ZoneCommand::SetSource {
                zone,
                preference: match preference {
                    SourceArg::HostLocalFirst => ZoneSourcePreference::HostLocalFirst,
                    SourceArg::QualityFirst => ZoneSourcePreference::QualityFirst,
                },
            },
            ZoneSubcommand::SetChannels { zone, changes } => ZoneCommand::SetChannels { zone, changes },
            ZoneSubcommand::SetTransport { zone, preference } => ZoneCommand::SetTransport {
                zone,
                preference: match preference {
                    TransportArg::Raw => ZoneTransportPreference::Raw,
                    TransportArg::Pcm => ZoneTransportPreference::Pcm,
                    TransportArg::Opus => ZoneTransportPreference::Opus,
                },
            },
            ZoneSubcommand::SetMixing {
                zone,
                background_percent,
                latency_limit,
            } => ZoneCommand::SetMixing {
                zone,
                background_percent,
                latency_limit,
            },
        })
    }
}

fn parse_channel_changes(value: &str) -> Result<ZoneChannelChanges, serde_json::Error> {
    serde_json::from_str(value)
}

fn required_output(id: Option<String>, locale: Locale) -> Result<String, CliError> {
    id.ok_or_else(|| {
        CliError::new(
            CliErrorCode::InvalidArgument,
            locale.text(
                "Specify an output ID; use output list.",
                "请指定输出 ID，可用 output list 查看。",
            ),
        )
    })
}
