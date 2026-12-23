use std::{
    io::{self, Write},
    process::ExitCode,
    time::Duration,
};

use anyhow::{Context as _, Result, anyhow};
use lianyin_local_ipc::contract::{CliCommand, CliError, CliErrorCode, CliResponse, ServiceCommand, SetupCommand};
use lianyin_share::structs::bootstrap::{SetupPermissionEffectiveStatus, SetupPermissionKind, SetupPermissionState};

use super::{
    args::{Cli, Group},
    output,
    preferences::{self, Locale},
};

use super::terminal::{RequestFailed, Terminal, query, rendered};

pub(super) async fn run(cli: &Cli, ctx: &output::Context) -> ExitCode {
    let explicit_language = match &cli.group {
        Some(Group::Language { locale: Some(locale) }) => Some(*locale),
        _ => None,
    };
    let interactive = cli.interactive();
    if !interactive && explicit_language.is_none() {
        return super::render(
            CliResponse::failure(
                uuid::Uuid::now_v7().to_string(),
                CliError::new(
                    CliErrorCode::InvalidArgument,
                    ctx.locale.text("Interactive input required; use `setup status` and explicit setup commands, or `language zh-CN|en`.", "此命令需要交互输入；自动化请使用 setup status 及逐项设置命令，语言可用 language zh-CN 或 language en 设置。"),
                ),
            ),
            cli.json,
            None,
            ctx,
        );
    }
    let mut context = ctx.clone();
    let result = execute(cli, &mut context, explicit_language).await;
    let ctx = &context;
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => super::terminal::failure(error, cli.json, ctx),
    }
}

async fn execute(cli: &Cli, ctx: &mut output::Context, explicit_language: Option<Locale>) -> Result<()> {
    let profile = lianyin_share::data_dir();
    let saved = preferences::load(&profile)?;
    let mut terminal = Terminal::new(saved.unwrap_or(ctx.locale));
    let language_command = matches!(&cli.group, Some(Group::Language { .. }));
    if saved.is_none() || language_command {
        let language = match explicit_language {
            Some(language) => language,
            None => terminal.choose_language().await?,
        };
        preferences::save(&profile, language)?;
        terminal.locale = language;
    }
    ctx.locale = terminal.locale;
    if language_command {
        if !cli.json {
            writeln!(
                io::stdout(),
                "{}",
                terminal.locale.text("Language saved: English", "已记住语言：中文")
            )?;
            return Ok(());
        }
        return rendered(super::render(
            CliResponse::success(
                uuid::Uuid::now_v7().to_string(),
                serde_json::json!({"locale": terminal.locale.code()}),
            ),
            cli.json,
            None,
            ctx,
        ));
    }
    initialize(&mut terminal, ctx).await?;
    if cli.group.is_some() {
        continue_setup(&mut terminal, ctx).await?;
    }
    Ok(())
}

pub(super) async fn prepare_task(ctx: &output::Context) -> Result<()> {
    initialize(&mut Terminal::new(ctx.locale), ctx).await
}

async fn initialize(terminal: &mut Terminal, ctx: &output::Context) -> Result<()> {
    let status = super::host::run(super::host::Action::Start, ctx).await;
    if !status.ok {
        return Err(RequestFailed(status).into());
    }
    if status.data.as_ref().and_then(|d| d["phase"].as_str()) != Some("setup_required") {
        let phase = status
            .data
            .as_ref()
            .and_then(|d| d["phase"].as_str())
            .unwrap_or("unknown");
        if phase == "ready" {
            return Ok(());
        }
        rendered(super::render(
            status.clone(),
            false,
            Some(&CliCommand::Service(ServiceCommand::Status)),
            ctx,
        ))?;
        return Err(anyhow!(
            "{}",
            terminal.locale.text(
                "Continue with the action shown in service status.",
                "请按服务状态中的提示继续。"
            )
        ));
    }
    let snapshot = query(CliCommand::Setup(SetupCommand::Status)).await?;
    let name = terminal
        .ask("Device name", "设备名称", snapshot["display_name"].as_str())
        .await?;
    query(CliCommand::Setup(SetupCommand::SetName { name })).await?;
    let enabled = terminal
        .yes(
            "Enable network sharing? (y/n)",
            "启用网络共享？(y/n)",
            snapshot["sharing_enabled"].as_bool(),
        )
        .await?;
    query(CliCommand::Setup(SetupCommand::SetSharing { enabled })).await?;
    let permissions: Vec<SetupPermissionState> =
        serde_json::from_value(snapshot["permissions"].clone()).context("read setup permissions")?;
    for (kind, en, zh) in [
        (
            SetupPermissionKind::LocalNetwork,
            "Allow local network setup? (y/n)",
            "允许本地网络设置？(y/n)",
        ),
        (
            SetupPermissionKind::MediaNotifications,
            "Allow media notifications setup? (y/n)",
            "允许媒体通知设置？(y/n)",
        ),
        (
            SetupPermissionKind::Storage,
            "Allow storage setup? (y/n)",
            "允许存储访问设置？(y/n)",
        ),
    ] {
        if permissions
            .iter()
            .any(|p| p.kind == kind && p.effective_status == SetupPermissionEffectiveStatus::Satisfied)
        {
            continue;
        }
        let allowed = terminal.yes(en, zh, None).await?;
        query(CliCommand::Setup(SetupCommand::SetPermission { kind, allowed })).await?;
    }
    writeln!(
        io::stdout(),
        "{}",
        lianyin_share::license::terms(if terminal.locale == Locale::Chinese {
            "zh-cn"
        } else {
            "en"
        })
    )?;
    if !terminal
        .yes("Accept these terms? (y/n)", "是否接受以上条款？(y/n)", None)
        .await?
    {
        return Err(io::Error::from(io::ErrorKind::Interrupted).into());
    }
    query(CliCommand::Setup(SetupCommand::Complete {
        accepted_license_version: Some(lianyin_share::license::LICENSE_VERSION.into()),
    }))
    .await?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        let status = super::service_status(uuid::Uuid::now_v7().to_string()).await;
        if !status.ok {
            return Err(RequestFailed(status).into());
        }
        let phase = status
            .data
            .as_ref()
            .and_then(|d| d["phase"].as_str())
            .unwrap_or("unknown");
        if !matches!(phase, "starting" | "setup_required") || tokio::time::Instant::now() >= deadline {
            rendered(super::render(
                status.clone(),
                false,
                Some(&CliCommand::Service(ServiceCommand::Status)),
                ctx,
            ))?;
            if phase != "ready" {
                return Err(anyhow!(
                    "{}",
                    terminal.locale.text(
                        "Check service status for the next step.",
                        "请按服务状态中的下一步操作继续。"
                    )
                ));
            }
            return Ok(());
        }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(200)) => {},
            result = tokio::signal::ctrl_c() => {
                result?;
                return Err(io::Error::from(io::ErrorKind::Interrupted).into());
            }
        }
    }
}

async fn continue_setup(terminal: &mut Terminal, ctx: &output::Context) -> Result<()> {
    loop {
        writeln!(
            io::stdout(),
            "{}",
            ctx.locale.text(
                "1 Add a library · 2 Connect a device · 0 Finish",
                "1 添加曲库 · 2 连接设备 · 0 完成"
            )
        )?;
        match terminal.ask("Next", "下一步", Some("0")).await?.as_str() {
            "0" => return Ok(()),
            "1" => {
                let Some(command) = super::library_flow::select(ctx).await? else {
                    continue;
                };
                let response = super::send_cli_command(uuid::Uuid::now_v7().to_string(), command.clone()).await;
                if !response.ok {
                    return Err(RequestFailed(response).into());
                }
                if let Some(exit) = super::wait::observe_submission(&command, &response, ctx).await? {
                    rendered(exit)?;
                } else {
                    rendered(super::render(response, false, Some(&command), ctx))?;
                }
                return Ok(());
            }
            "2" => return super::connect_flow::pair(ctx, None).await,
            _ => {}
        }
    }
}
