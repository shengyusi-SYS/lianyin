use clap::{Args, Subcommand};
use lianyin_local_ipc::contract::{CliError, CliErrorCode, OutputCommand};

use super::{args::CollectionPageArgs, preferences::Locale};

#[derive(Clone, Debug, Args)]
pub(super) struct OutputArgs {
    #[command(subcommand)]
    command: OutputSubcommand,
}

#[derive(Clone, Debug, Subcommand)]
enum OutputSubcommand {
    /// List local and known remote outputs, settings and occupancy.
    List(CollectionPageArgs),
    /// List incoming requests to use this device's outputs.
    Pending(CollectionPageArgs),
    /// Show Zones using an output, including incomplete remote observations.
    Usage { device_id: Option<String> },
    /// Show this backend's Zone joining policy for an output.
    JoinPolicy { device_id: Option<String> },
    /// Require membership for a local output, or allow a remote provider to join.
    SetJoinPolicy {
        device_id: Option<String>,
        #[arg(long, action = clap::ArgAction::Set)]
        enabled: bool,
    },
    /// Enable or disable a local output.
    SetEnabled {
        device_id: Option<String>,
        #[arg(long, action = clap::ArgAction::Set)]
        enabled: bool,
    },
    /// Rename a local output, or clear its nickname.
    Rename {
        device_id: Option<String>,
        #[arg(long, required_unless_present = "clear", conflicts_with = "clear")]
        name: Option<String>,
        #[arg(long)]
        clear: bool,
    },
    /// Set local output delay compensation (0–5000 ms).
    SetDelay {
        device_id: Option<String>,
        #[arg(long)]
        milliseconds: f32,
    },
    /// Automatically approve incoming output requests on this device.
    SetAutoApprove {
        #[arg(long, action = clap::ArgAction::Set)]
        enabled: bool,
    },
    /// Set whether a local output can restore its sharing relationship.
    SetAutoRestore {
        device_id: Option<String>,
        #[arg(long, action = clap::ArgAction::Set)]
        enabled: bool,
    },
    /// Request use of a local or remote output.
    Claim { device_id: Option<String> },
    /// Release an output; local outputs become available for sharing.
    Release { device_id: Option<String> },
    /// Approve or decline an incoming output request.
    Respond {
        #[arg(long)]
        request_id: String,
        #[arg(long, action = clap::ArgAction::Set)]
        approve: bool,
    },
    /// Cancel an outgoing request using the IDs returned by claim.
    CancelClaim {
        #[arg(long)]
        endpoint_id: String,
        #[arg(long)]
        request_id: String,
    },
    /// End another device's occupancy of a local output.
    ForceRelease { device_id: Option<String> },
    /// Revoke sharing of a local output.
    RevokeSharing { device_id: Option<String> },
}

impl OutputArgs {
    pub(super) fn needs_selection(&self) -> bool {
        match &self.command {
            OutputSubcommand::Usage { device_id }
            | OutputSubcommand::JoinPolicy { device_id }
            | OutputSubcommand::SetJoinPolicy { device_id, .. }
            | OutputSubcommand::SetEnabled { device_id, .. }
            | OutputSubcommand::Rename { device_id, .. }
            | OutputSubcommand::SetDelay { device_id, .. }
            | OutputSubcommand::SetAutoRestore { device_id, .. }
            | OutputSubcommand::Claim { device_id }
            | OutputSubcommand::Release { device_id }
            | OutputSubcommand::ForceRelease { device_id }
            | OutputSubcommand::RevokeSharing { device_id } => device_id.is_none(),
            _ => false,
        }
    }

    pub(super) fn allows_remote(&self) -> bool {
        matches!(
            self.command,
            OutputSubcommand::Claim { .. }
                | OutputSubcommand::Release { .. }
                | OutputSubcommand::Usage { .. }
                | OutputSubcommand::JoinPolicy { .. }
                | OutputSubcommand::SetJoinPolicy { .. }
        )
    }

    pub(super) fn with_device(mut self, id: String) -> Self {
        match &mut self.command {
            OutputSubcommand::Usage { device_id }
            | OutputSubcommand::JoinPolicy { device_id }
            | OutputSubcommand::SetJoinPolicy { device_id, .. }
            | OutputSubcommand::SetEnabled { device_id, .. }
            | OutputSubcommand::Rename { device_id, .. }
            | OutputSubcommand::SetDelay { device_id, .. }
            | OutputSubcommand::SetAutoRestore { device_id, .. }
            | OutputSubcommand::Claim { device_id }
            | OutputSubcommand::Release { device_id }
            | OutputSubcommand::ForceRelease { device_id }
            | OutputSubcommand::RevokeSharing { device_id } => *device_id = Some(id),
            _ => {}
        }
        self
    }

    pub(super) fn into_command(self, locale: Locale) -> Result<OutputCommand, CliError> {
        let required = |id: Option<String>| {
            id.ok_or_else(|| {
                CliError::new(
                    CliErrorCode::InvalidArgument,
                    locale.text("Choose an output or supply its ID.", "请选择输出或提供输出 ID。"),
                )
            })
        };
        Ok(match self.command {
            OutputSubcommand::List(page) => OutputCommand::List(page.into_page()),
            OutputSubcommand::Pending(page) => OutputCommand::Pending(page.into_page()),
            OutputSubcommand::Usage { device_id } => OutputCommand::Usage {
                device_id: required(device_id)?,
            },
            OutputSubcommand::JoinPolicy { device_id } => OutputCommand::JoinPolicy {
                device_id: required(device_id)?,
            },
            OutputSubcommand::SetJoinPolicy { device_id, enabled } => OutputCommand::SetJoinPolicy {
                device_id: required(device_id)?,
                enabled,
            },
            OutputSubcommand::SetAutoApprove { enabled } => OutputCommand::SetAutoApprove { enabled },
            OutputSubcommand::SetEnabled { device_id, enabled } => OutputCommand::SetEnabled {
                device_id: required(device_id)?,
                enabled,
            },
            OutputSubcommand::Rename { device_id, name, .. } => OutputCommand::Rename {
                device_id: required(device_id)?,
                name,
            },
            OutputSubcommand::SetDelay {
                device_id,
                milliseconds,
            } => {
                if !milliseconds.is_finite() || !(0.0..=5000.0).contains(&milliseconds) {
                    return Err(CliError::new(
                        CliErrorCode::InvalidArgument,
                        locale.text(
                            "Delay must be between 0 and 5000 milliseconds.",
                            "延迟须为 0—5000 毫秒。",
                        ),
                    ));
                }
                OutputCommand::SetDelay {
                    device_id: required(device_id)?,
                    milliseconds,
                }
            }
            OutputSubcommand::SetAutoRestore { device_id, enabled } => OutputCommand::SetAutoRestore {
                device_id: required(device_id)?,
                enabled,
            },
            OutputSubcommand::Claim { device_id } => OutputCommand::Claim {
                device_id: required(device_id)?,
            },
            OutputSubcommand::Release { device_id } => OutputCommand::Release {
                device_id: required(device_id)?,
            },
            OutputSubcommand::Respond { request_id, approve } => OutputCommand::Respond { request_id, approve },
            OutputSubcommand::CancelClaim {
                endpoint_id,
                request_id,
            } => OutputCommand::CancelClaim {
                endpoint_id,
                request_id,
            },
            OutputSubcommand::ForceRelease { device_id } => OutputCommand::ForceRelease {
                device_id: required(device_id)?,
            },
            OutputSubcommand::RevokeSharing { device_id } => OutputCommand::RevokeSharing {
                device_id: required(device_id)?,
            },
        })
    }
}

pub(super) async fn select(
    args: &OutputArgs,
    ctx: &super::output::Context,
) -> anyhow::Result<Option<lianyin_local_ipc::contract::CliCommand>> {
    use super::terminal::{Pick, Terminal, distinct_labels};
    use lianyin_local_ipc::contract::CliCommand;
    let (mut devices, viewer) = super::zone_flow::outputs().await?;
    if !args.allows_remote() {
        devices.retain(|device| device.endpoint_id.is_none() && !device.id.starts_with("remote:"));
    }
    let items = devices
        .iter()
        .map(|device| (device.id.clone(), label(device, viewer, ctx)))
        .collect::<Vec<_>>();
    let labels = distinct_labels(&items, ctx.details);
    Ok(match Terminal::new(ctx.locale).choose(&labels, false, false).await? {
        Pick::Item(index) => Some(CliCommand::Output(
            args.clone()
                .with_device(items[index].0.clone())
                .into_command(ctx.locale)
                .map_err(|error| {
                    super::terminal::RequestFailed(lianyin_local_ipc::contract::CliResponse::failure(
                        uuid::Uuid::now_v7().to_string(),
                        error,
                    ))
                })?,
        )),
        _ => None,
    })
}

pub(super) fn selection_command(command: &OutputCommand, ctx: &super::output::Context) -> Option<String> {
    let mut words = vec!["output".to_owned()];
    match command {
        OutputCommand::SetEnabled { enabled, .. } => {
            words.extend(["set-enabled".into(), "--enabled".into(), enabled.to_string()])
        }
        OutputCommand::Rename { name, .. } => {
            words.push("rename".into());
            match name {
                Some(name) => words.extend(["--name".into(), name.clone()]),
                None => words.push("--clear".into()),
            }
        }
        OutputCommand::SetDelay { milliseconds, .. } => {
            words.extend(["set-delay".into(), "--milliseconds".into(), milliseconds.to_string()])
        }
        OutputCommand::SetAutoRestore { enabled, .. } => {
            words.extend(["set-auto-restore".into(), "--enabled".into(), enabled.to_string()])
        }
        OutputCommand::Usage { .. } => words.push("usage".into()),
        OutputCommand::JoinPolicy { .. } => words.push("join-policy".into()),
        OutputCommand::SetJoinPolicy { enabled, .. } => {
            words.extend(["set-join-policy".into(), "--enabled".into(), enabled.to_string()])
        }
        OutputCommand::Claim { .. } => words.push("claim".into()),
        OutputCommand::Release { .. } => words.push("release".into()),
        OutputCommand::ForceRelease { .. } => words.push("force-release".into()),
        OutputCommand::RevokeSharing { .. } => words.push("revoke-sharing".into()),
        _ => return None,
    }
    Some(ctx.command(words))
}

/// Shared human label for output lists and task choices.
pub(super) fn label(
    device: &lianyin_share::structs::player_state::AudioDeviceInfoSerializable,
    viewer: lianyin_share::EndpointId,
    ctx: &super::output::Context,
) -> String {
    use super::locale::message;
    use lianyin_share::structs::player_state::{DeviceOccupancy, DeviceStatus};
    let name = device.nickname.as_deref().unwrap_or(&device.name);
    let owner = device.client_name.as_deref().unwrap_or_else(|| {
        if device.endpoint_id.is_none() {
            ctx.locale.text("local", "本机")
        } else {
            ctx.locale.text("remote", "远端")
        }
    });
    let occupancy = match device.occupancy.occupant_endpoint(device.endpoint_id.unwrap_or(viewer)) {
        None => ctx.locale.text("available", "空闲").to_owned(),
        Some(endpoint) if endpoint == viewer => ctx.locale.text("in use here", "本机使用中").to_owned(),
        Some(_) => {
            let name = match &device.occupancy {
                DeviceOccupancy::OccupiedOther { owner_display_name, .. } => owner_display_name.as_str(),
                _ => owner,
            };
            message!(ctx, "used by {name}", "由 {name} 使用")
        }
    };
    let status = match device.status {
        DeviceStatus::Disconnected => ctx.locale.text("disconnected", "未连接"),
        DeviceStatus::Connected => ctx.locale.text("connected", "已连接"),
        DeviceStatus::Opening => ctx.locale.text("opening", "正在打开"),
        DeviceStatus::Recovering => ctx.locale.text("recovering", "正在恢复"),
        DeviceStatus::Ready => ctx.locale.text("ready", "就绪"),
        DeviceStatus::Playing => ctx.locale.text("playing", "播放中"),
        DeviceStatus::Error => ctx.locale.text("error", "出错"),
    };
    let mut label = format!("{name} · {owner} · {occupancy} · {status}");
    if !device.enabled {
        label.push_str(ctx.locale.text(" · disabled", " · 已停用"));
    }
    if device.candidate_online == Some(false) {
        label.push_str(ctx.locale.text(" · offline", " · 离线"));
    }
    label
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::args::{Cli, Group};
    use clap::Parser;

    #[test]
    fn selected_output_keeps_the_exact_id_for_configuration() {
        let cli = Cli::try_parse_from(["lianyinctl", "output", "set-delay", "--milliseconds", "12"]).unwrap();
        let Some(Group::Output(args)) = cli.group else {
            panic!("output command")
        };
        assert!(args.needs_selection());
        let command = args
            .with_device("wasapi:{a}.{b}".into())
            .into_command(Locale::English)
            .unwrap();
        assert!(
            matches!(command, OutputCommand::SetDelay { device_id, milliseconds } if device_id == "wasapi:{a}.{b}" && milliseconds == 12.0)
        );
    }
}
