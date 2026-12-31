use super::{Terminal, output, query};
use crate::terminal::submit_and_observe;
use anyhow::{Result, bail};
use lianyin_local_ipc::contract::{CliCommand, CommercialCommand};
use lianyin_share::structs::commercial_authorization::{
    CommercialAccessView, CommercialAuthorizationView, CommercialPageKind, CommercialPrimaryAction,
    CommercialSessionView,
};
use std::io::{self, Write};

pub(super) async fn ensure_active(terminal: &mut Terminal, ctx: &output::Context) -> Result<()> {
    let mut authorization = account_view(CommercialCommand::Status).await?;
    while authorization.access != CommercialAccessView::Active {
        let signed_out = authorization.session == CommercialSessionView::SignedOut;
        if !signed_out {
            writeln!(
                io::stdout(),
                "{}",
                terminal.locale.text(
                    "1 Activate with this account · 2 Ask another device",
                    "1 用当前账号激活 · 2 请求其他设备代激活"
                )
            )?;
            match terminal.ask("Activation", "激活方式", None).await?.as_str() {
                "1" => {
                    authorization = activate_current(terminal, authorization.primary_action).await?;
                    continue;
                }
                "2" => {}
                _ => continue,
            }
        }

        writeln!(
            io::stdout(),
            "{}",
            terminal.locale.text("Choose a helper device", "选择协助激活的设备")
        )?;
        if let Some(endpoint_id) = super::select(terminal).await? {
            submit_and_observe(
                CliCommand::Commercial(CommercialCommand::ActivationStart { endpoint_id }),
                ctx,
            )
            .await?;
        } else if signed_out {
            return Err(io::Error::from(io::ErrorKind::Interrupted).into());
        }
        // Assisted activation returns an operation receipt, not an account view.
        authorization = account_view(CommercialCommand::Status).await?;
    }
    Ok(())
}

async fn account_view(command: CommercialCommand) -> Result<CommercialAuthorizationView> {
    Ok(serde_json::from_value(query(CliCommand::Commercial(command)).await?)?)
}

async fn activate_current(
    terminal: &mut Terminal,
    action: CommercialPrimaryAction,
) -> Result<CommercialAuthorizationView> {
    let command = match action {
        CommercialPrimaryAction::EnableCurrent => return account_view(CommercialCommand::ActivateDevice).await,
        CommercialPrimaryAction::StartTrial => {
            if !terminal
                .yes("Start the account trial? (y/n)", "开始账号试用？(y/n)", Some(true))
                .await?
            {
                return Err(io::Error::from(io::ErrorKind::Interrupted).into());
            }
            CommercialCommand::StartTrial
        }
        CommercialPrimaryAction::OpenEntitlements | CommercialPrimaryAction::OpenAccountCenter => {
            let link = query(CliCommand::Commercial(CommercialCommand::PageUrl {
                page: CommercialPageKind::Entitlements,
            }))
            .await?;
            writeln!(
                io::stdout(),
                "{}: {}",
                terminal.locale.text("Manage account", "管理账号"),
                link["url"].as_str().unwrap_or("")
            )?;
            terminal
                .ask(
                    "Press Enter after updating the account",
                    "完成账号操作后按回车继续",
                    None,
                )
                .await?;
            CommercialCommand::Verify
        }
        _ => bail!(
            "{}",
            terminal.locale.text(
                "Account is not ready for activation; use account status.",
                "账号尚未满足激活条件，请查看 account status。"
            )
        ),
    };
    let updated = account_view(command).await?;
    if updated.primary_action == CommercialPrimaryAction::EnableCurrent {
        account_view(CommercialCommand::ActivateDevice).await
    } else {
        Ok(updated)
    }
}
