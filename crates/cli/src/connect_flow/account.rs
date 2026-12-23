use super::{RequestFailed, Terminal, output, query};
use anyhow::{Result, bail};
use lianyin_local_ipc::contract::{CliCommand, CommercialCommand};
use lianyin_share::structs::commercial_authorization::{
    CommercialAccessView, CommercialAuthorizationView, CommercialPageKind, CommercialPrimaryAction,
    CommercialSessionView,
};
use std::io::{self, Write};

pub(super) async fn ensure_active(terminal: &mut Terminal, ctx: &output::Context) -> Result<()> {
    loop {
        let authorization: CommercialAuthorizationView =
            serde_json::from_value(query(CliCommand::Commercial(CommercialCommand::Status)).await?)?;
        if authorization.access == CommercialAccessView::Active {
            return Ok(());
        }
        writeln!(
            io::stdout(),
            "{}",
            terminal.locale.text(
                "1 Sign in and activate · 2 Ask another device to activate this device",
                "1 登录并激活 · 2 请求另一设备代激活本机"
            )
        )?;
        match terminal.ask("Activation", "激活方式", None).await?.as_str() {
            "2" => {
                let Some(endpoint_id) = super::select(terminal).await? else {
                    continue;
                };
                let command = CliCommand::Commercial(CommercialCommand::ActivationStart { endpoint_id });
                let response = crate::send_cli_command(uuid::Uuid::now_v7().to_string(), command.clone()).await;
                if !response.ok {
                    return Err(RequestFailed(response).into());
                }
                if let Some(exit) = crate::wait::observe_submission(&command, &response, ctx).await? {
                    crate::terminal::rendered(exit)?;
                }
            }
            "1" => {
                let mut authorization = authorization;
                if authorization.session == CommercialSessionView::SignedOut {
                    let response = crate::commercial_login(uuid::Uuid::now_v7().to_string(), ctx).await;
                    if !response.ok {
                        return Err(RequestFailed(response).into());
                    }
                    authorization =
                        serde_json::from_value(query(CliCommand::Commercial(CommercialCommand::Status)).await?)?;
                }
                let command = match authorization.primary_action {
                    CommercialPrimaryAction::EnableCurrent => CommercialCommand::ActivateDevice,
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
                    CommercialPrimaryAction::None if authorization.access == CommercialAccessView::Active => {
                        return Ok(());
                    }
                    _ => {
                        bail!(
                            "{}",
                            terminal.locale.text(
                                "Account is not ready for activation; use account status.",
                                "账号尚未满足激活条件，请查看 account status。"
                            )
                        );
                    }
                };
                query(CliCommand::Commercial(command)).await?;
                let refreshed: CommercialAuthorizationView =
                    serde_json::from_value(query(CliCommand::Commercial(CommercialCommand::Status)).await?)?;
                if refreshed.access == CommercialAccessView::AvailableToEnable {
                    query(CliCommand::Commercial(CommercialCommand::ActivateDevice)).await?;
                }
            }
            _ => continue,
        }
    }
}
