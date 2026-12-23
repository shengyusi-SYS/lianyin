use std::time::Duration;

use clap::{Args, Subcommand, ValueEnum};
use lianyin_local_ipc::contract::CommercialCommand;
use lianyin_share::structs::commercial_authorization::CommercialPageKind;

use super::wait::WaitOptions;

#[derive(Debug, Args)]
#[command(
    after_help = "Examples:\n  lianyinctl account status\n  lianyinctl account login\n  lianyinctl account activate\n  lianyinctl node discover\n  lianyinctl account activate --via <HELPER-ID>"
)]
pub(super) struct AccountArgs {
    #[command(subcommand)]
    command: AccountSubcommand,
}

#[derive(Debug, Subcommand)]
enum AccountSubcommand {
    /// Show account and device authorization, with the next action.
    Status,
    /// Sign in using the displayed browser link and code.
    Login {
        #[command(subcommand)]
        action: Option<LoginAction>,
    },
    /// Refresh authorization after changing rights or devices on the website.
    Verify,
    /// Activate this device with your account, or ask another device to help.
    #[command(alias = "activate-device")]
    Activate {
        /// Ask this GUI device to activate the local device.
        #[arg(long)]
        via: Option<String>,
    },
    /// Start the current account's trial.
    StartTrial,
    /// Print a management link to open in any browser.
    Link {
        #[arg(value_enum)]
        page: PageArg,
    },
    /// Track or cancel this device's request for assisted activation.
    Activation {
        #[command(subcommand)]
        command: ActivationSubcommand,
    },
    /// End this instance's account session.
    Logout,
}

#[derive(Debug, Subcommand)]
enum LoginAction {
    /// Start device login and return the link and short code.
    Start,
    /// Wait for a started device login to finish.
    Wait {
        #[arg(long)]
        attempt_id: String,
    },
    /// Cancel a started device login.
    Cancel {
        #[arg(long)]
        attempt_id: String,
    },
}

#[derive(Debug, Subcommand)]
enum ActivationSubcommand {
    /// Read the current or most recent request.
    Status,
    /// Wait for activation to be installed on this device.
    Wait {
        /// Observe this request; otherwise bind to the first request found.
        #[arg(long)]
        operation_id: Option<uuid::Uuid>,
        /// Seconds to wait. Ctrl-C ends observation; the request continues.
        #[arg(long, default_value_t = 450, value_parser = clap::value_parser!(u32).range(1..))]
        timeout: u32,
    },
    /// Cancel this request, or return its installed result if already complete.
    Cancel {
        #[arg(long)]
        operation_id: uuid::Uuid,
    },
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum PageArg {
    Account,
    Entitlements,
    Devices,
}

impl AccountArgs {
    pub(super) fn login_start_only(&self) -> bool {
        matches!(
            self.command,
            AccountSubcommand::Login {
                action: Some(LoginAction::Start)
            }
        )
    }

    pub(super) fn login_wait(&self) -> Option<&str> {
        match &self.command {
            AccountSubcommand::Login {
                action: Some(LoginAction::Wait { attempt_id }),
            } => Some(attempt_id),
            _ => None,
        }
    }

    pub(super) fn wait_options(&self) -> Option<WaitOptions> {
        match &self.command {
            AccountSubcommand::Activation {
                command: ActivationSubcommand::Wait { operation_id, timeout },
            } => Some(WaitOptions {
                timeout: Duration::from_secs(u64::from(*timeout)),
                expected_id: operation_id.map(|id| id.to_string()),
            }),
            _ => None,
        }
    }

    pub(super) fn into_command(self) -> CommercialCommand {
        match self.command {
            AccountSubcommand::Status => CommercialCommand::Status,
            AccountSubcommand::Login {
                action: None | Some(LoginAction::Start),
            } => CommercialCommand::LoginStart,
            AccountSubcommand::Login {
                action: Some(LoginAction::Wait { attempt_id }),
            } => CommercialCommand::LoginPoll { attempt_id },
            AccountSubcommand::Login {
                action: Some(LoginAction::Cancel { attempt_id }),
            } => CommercialCommand::LoginCancel { attempt_id },
            AccountSubcommand::Verify => CommercialCommand::Verify,
            AccountSubcommand::Activate { via: None } => CommercialCommand::ActivateDevice,
            AccountSubcommand::Activate { via: Some(endpoint_id) } => {
                CommercialCommand::ActivationStart { endpoint_id }
            }
            AccountSubcommand::StartTrial => CommercialCommand::StartTrial,
            AccountSubcommand::Link { page } => CommercialCommand::PageUrl {
                page: match page {
                    PageArg::Account => CommercialPageKind::AccountCenter,
                    PageArg::Entitlements => CommercialPageKind::Entitlements,
                    PageArg::Devices => CommercialPageKind::Devices,
                },
            },
            AccountSubcommand::Activation { command } => match command {
                ActivationSubcommand::Status | ActivationSubcommand::Wait { .. } => CommercialCommand::ActivationStatus,
                ActivationSubcommand::Cancel { operation_id } => CommercialCommand::ActivationCancel {
                    operation_id: operation_id.to_string(),
                },
            },
            AccountSubcommand::Logout => CommercialCommand::Logout,
        }
    }
}
