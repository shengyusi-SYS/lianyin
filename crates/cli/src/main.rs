#![cfg_attr(
    not(any(target_os = "linux", target_os = "macos", target_os = "windows")),
    allow(dead_code, unused_imports)
)]

use std::{future::Future, io::Write, process::ExitCode};

mod account;
mod args;
mod audio_input_flow;
mod audio_output;
mod connect_flow;
mod content_flow;
mod discovery;
mod execution;
mod home_flow;
mod host;
mod library;
mod library_flow;
mod locale;
mod management;
mod music;
mod output;
mod overview;
mod playback;
mod playback_flow;
mod preferences;
mod queue;
mod queue_flow;
mod shell;
mod source;
mod subscription;
mod terminal;
mod update;
mod wait;
mod wizard;
mod zone;
mod zone_flow;

use args::*;
use clap::FromArgMatches;
#[cfg(test)]
use clap::Parser;
#[cfg(test)]
use lianyin_local_ipc::{client::transport_failure, transport::CliTransportError};
use lianyin_local_ipc::{
    client::{send_cli_command, service_status},
    contract::{
        CliCommand, CliError, CliErrorCode, CliErrorDetails, CliResponse, CommercialCommand, LibraryCommand,
        ServiceCommand, UpdateCommand, ZoneCommand,
    },
};
use lianyin_share::license::LOCAL_PREVIEW;
use serde_json::json;
use uuid::Uuid;

use lianyin_share::structs::commercial_authorization::{
    CommercialAuthorizationView, CommercialDeviceLoginPoll, CommercialDeviceLoginStart, CommercialSessionView,
};

const COMMERCIAL_ACCOUNT_SWITCH_REMINDER_EN: &str = "If you switch accounts, the old account's authorization will be overwritten, and its device slot will not be released.";

#[derive(Debug, PartialEq, Eq)]
struct CommercialLoginPrelude {
    reminder: Option<&'static str>,
    command: CommercialCommand,
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
fn main() -> ExitCode {
    let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(runtime) => runtime,
        Err(error) => {
            let _ = writeln!(std::io::stderr(), "无法启动 CLI / Could not start CLI: {error}");
            return ExitCode::from(5);
        }
    };
    let exit = runtime.block_on(run());
    // Explicit PCM input may still have a blocking stdin read after Ctrl-C.
    runtime.shutdown_background();
    exit
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
async fn run() -> ExitCode {
    let arguments: Vec<_> = std::env::args_os().collect();
    let language = match locale::resolve(&arguments) {
        Ok(language) => language,
        Err(error) => {
            return render(
                CliResponse::failure(
                    Uuid::now_v7().to_string(),
                    CliError::new(
                        CliErrorCode::InvalidArgument,
                        format!("读取语言设置失败 / Could not read language settings: {error}"),
                    ),
                ),
                arguments.iter().any(|argument| argument == "--json"),
                None,
                &output::Context::default(),
            );
        }
    };
    let cli = match execution::parse(&arguments, language) {
        Ok(cli) => cli,
        Err(exit) => return exit,
    };
    let mut ctx = output::Context {
        program: arguments.first().map(|value| value.to_string_lossy().into_owned()),
        data_dir: cli.profile.data_dir.clone(),
        locale: language,
        details: cli.details,
        ..Default::default()
    };
    if let Some(exit) = execution::local(&cli, &ctx) {
        return exit;
    }
    if let Err(error) = lianyin_share::initialize_data_dir(cli.profile.data_dir.clone()) {
        let code = match &error {
            lianyin_share::DataDirectoryError::AlreadyInitialized => CliErrorCode::Internal,
            lianyin_share::DataDirectoryError::Prepare(_) => CliErrorCode::Unavailable,
        };
        return render(
            CliResponse::failure(Uuid::now_v7().to_string(), CliError::new(code, error.to_string())),
            cli.json,
            None,
            &ctx,
        );
    }

    if matches!(cli.group, Some(Group::Shell)) {
        if !cli.interactive() {
            return execution::invalid(
                ctx.locale
                    .text("The shell needs an interactive terminal.", "交互模式需要终端。"),
                cli.json,
                &ctx,
            );
        }
        return shell::run(ctx, cli.no_wait).await;
    }
    if cli.group.is_none() && cli.interactive() {
        let profile = lianyin_share::data_dir();
        if !LOCAL_PREVIEW
            && (preferences::load(&profile).ok().flatten().is_none()
                || host::phase(&service_status(Uuid::now_v7().to_string()).await) == Some("setup_required"))
        {
            let exit = wizard::run(&cli, &ctx).await;
            if exit != ExitCode::SUCCESS {
                return exit;
            }
            ctx.locale = preferences::load(&profile).ok().flatten().unwrap_or(ctx.locale);
        }
        return shell::run(ctx, cli.no_wait).await;
    }
    execution::execute(cli, ctx).await
}

fn invalid_cli_response(request_id: String, error: &clap::Error) -> CliResponse {
    CliResponse::failure(
        request_id,
        CliError::new(CliErrorCode::InvalidArgument, error.to_string()),
    )
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
fn main() -> ExitCode {
    eprintln!("lianyinctl is supported on Linux, macOS, and Windows");
    ExitCode::from(3)
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
async fn commercial_login(request_id: String, ctx: &output::Context) -> CliResponse {
    let (baseline_session, started) = start_commercial_login(request_id.clone(), send_cli_command, |reminder| {
        let mut stderr = std::io::stderr().lock();
        write_commercial_login_reminder(
            &mut stderr,
            reminder.map(|_| {
                ctx.locale.text(
                    COMMERCIAL_ACCOUNT_SWITCH_REMINDER_EN,
                    "切换账号将覆盖原账号授权，原账号的设备名额仍需在设备管理中释放。",
                )
            }),
        );
    })
    .await;
    if !started.ok {
        return started;
    }
    let Some(data) = started.data else {
        return internal_failure(request_id, "commercial login start returned no data");
    };
    let start: CommercialDeviceLoginStart = match serde_json::from_value(data) {
        Ok(start) => start,
        Err(error) => return internal_failure(request_id, format!("invalid commercial login start response: {error}")),
    };

    for instruction in commercial_login_instructions(&start, ctx) {
        eprintln!("{instruction}");
    }
    wait_commercial_login(
        request_id,
        start.attempt_id,
        start.poll_interval_seconds.max(1),
        Some(start.expires_at),
        baseline_session,
        true,
        send_cli_command,
    )
    .await
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
async fn wait_commercial_login<SendCommand, SendCommandFuture>(
    request_id: String,
    attempt_id: String,
    mut interval_seconds: u64,
    expires_at: Option<u64>,
    baseline_session: Option<CommercialSessionView>,
    cancel_on_interrupt: bool,
    mut send_command: SendCommand,
) -> CliResponse
where
    SendCommand: FnMut(String, CliCommand) -> SendCommandFuture,
    SendCommandFuture: Future<Output = CliResponse>,
{
    loop {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        if expires_at.is_some_and(|expiry| now >= expiry) {
            best_effort_cancel(&attempt_id).await;
            return CliResponse::failure(
                request_id,
                CliError::new(CliErrorCode::BackendError, "commercial login expired")
                    .with_details(CliErrorDetails::LoginExpired),
            );
        }

        let wait_seconds = expires_at.map_or(interval_seconds, |expiry| {
            interval_seconds.min(expiry.saturating_sub(now))
        });
        if wait_seconds > 0 {
            tokio::select! {
                _ = tokio::time::sleep(std::time::Duration::from_secs(wait_seconds)) => {}
                _ = tokio::signal::ctrl_c() => {
                    if cancel_on_interrupt { best_effort_cancel(&attempt_id).await; }
                    return CliResponse::failure(
                        request_id,
                        CliError::new(if cancel_on_interrupt { CliErrorCode::Unavailable } else { CliErrorCode::Cancelled }, if cancel_on_interrupt { "commercial login cancelled" } else { "commercial login wait interrupted" }),
                    );
                }
            }
        }

        let poll = send_command(
            Uuid::now_v7().to_string(),
            CliCommand::Commercial(CommercialCommand::LoginPoll {
                attempt_id: attempt_id.clone(),
            }),
        )
        .await;
        if !poll.ok {
            if poll
                .error
                .as_ref()
                .is_some_and(|error| error.code == CliErrorCode::Indeterminate)
            {
                let status = send_command(
                    Uuid::now_v7().to_string(),
                    CliCommand::Commercial(CommercialCommand::Status),
                )
                .await;
                if let Some(data) = recovered_login_data(baseline_session, status) {
                    return CliResponse::success(request_id, data);
                }
            }
            return match poll.error {
                Some(error) => CliResponse::failure(request_id, error),
                None => internal_failure(request_id, "commercial login poll failed without an error"),
            };
        }
        let Some(data) = poll.data else {
            return internal_failure(request_id, "commercial login poll returned no data");
        };
        let outcome: CommercialDeviceLoginPoll = match serde_json::from_value(data) {
            Ok(outcome) => outcome,
            Err(error) => {
                return internal_failure(request_id, format!("invalid commercial login poll response: {error}"));
            }
        };
        match outcome {
            CommercialDeviceLoginPoll::Pending { poll_interval_seconds } => {
                interval_seconds = poll_interval_seconds.max(1);
            }
            CommercialDeviceLoginPoll::Complete { authorization } => {
                return match serde_json::to_value(authorization) {
                    Ok(data) => CliResponse::success(request_id, data),
                    Err(error) => internal_failure(request_id, format!("failed to serialize authorization: {error}")),
                };
            }
            CommercialDeviceLoginPoll::AccessDenied => {
                return CliResponse::failure(
                    request_id,
                    CliError::new(CliErrorCode::BackendError, "commercial login was denied")
                        .with_details(CliErrorDetails::LoginDenied),
                );
            }
            CommercialDeviceLoginPoll::Expired => {
                return CliResponse::failure(
                    request_id,
                    CliError::new(CliErrorCode::BackendError, "commercial login expired")
                        .with_details(CliErrorDetails::LoginExpired),
                );
            }
        }
    }
}

fn commercial_authorization(response: &CliResponse) -> Option<CommercialAuthorizationView> {
    let data = response.ok.then_some(response.data.as_ref())??;
    serde_json::from_value(data.clone()).ok()
}

fn commercial_session(response: &CliResponse) -> Option<CommercialSessionView> {
    commercial_authorization(response).map(|authorization| authorization.session)
}

fn commercial_login_prelude(response: &CliResponse) -> CommercialLoginPrelude {
    let reminder = commercial_authorization(response)
        .as_ref()
        .is_some_and(CommercialAuthorizationView::should_show_account_switch_reminder)
        .then_some(COMMERCIAL_ACCOUNT_SWITCH_REMINDER_EN);
    CommercialLoginPrelude {
        reminder,
        command: CommercialCommand::LoginStart,
    }
}

fn write_commercial_login_reminder(writer: &mut impl Write, reminder: Option<&str>) {
    if let Some(reminder) = reminder {
        let _ = writeln!(writer, "{reminder}");
    }
}

async fn start_commercial_login<SendCommand, SendCommandFuture, ReminderSink>(
    request_id: String,
    mut send_command: SendCommand,
    mut reminder_sink: ReminderSink,
) -> (Option<CommercialSessionView>, CliResponse)
where
    SendCommand: FnMut(String, CliCommand) -> SendCommandFuture,
    SendCommandFuture: Future<Output = CliResponse>,
    ReminderSink: FnMut(Option<&str>),
{
    let baseline = send_command(
        Uuid::now_v7().to_string(),
        CliCommand::Commercial(CommercialCommand::Status),
    )
    .await;
    let baseline_session = commercial_session(&baseline);
    let prelude = commercial_login_prelude(&baseline);
    reminder_sink(prelude.reminder);
    let started = send_command(request_id, CliCommand::Commercial(prelude.command)).await;
    (baseline_session, started)
}

fn recovered_login_data(
    baseline_session: Option<CommercialSessionView>,
    response: CliResponse,
) -> Option<serde_json::Value> {
    if baseline_session != Some(CommercialSessionView::SignedOut)
        || commercial_session(&response) != Some(CommercialSessionView::SignedIn)
    {
        return None;
    }
    response.data
}

fn commercial_login_instructions(start: &CommercialDeviceLoginStart, ctx: &output::Context) -> Vec<String> {
    let mut instructions = vec![
        locale::message!(
            ctx,
            "Open this URL on any device: {}",
            "在任意设备打开此地址：{}",
            start.verification_uri
        ),
        locale::message!(ctx, "Enter code: {}", "输入短码：{}", start.user_code),
    ];
    if let Some(uri) = &start.verification_uri_complete {
        instructions.push(locale::message!(
            ctx,
            "Direct verification URL: {uri}",
            "直接验证地址：{uri}"
        ));
    }
    instructions
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
async fn best_effort_cancel(attempt_id: &str) {
    let _ = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        send_cli_command(
            Uuid::now_v7().to_string(),
            CliCommand::Commercial(CommercialCommand::LoginCancel {
                attempt_id: attempt_id.to_string(),
            }),
        ),
    )
    .await;
}

fn internal_failure(request_id: String, message: impl Into<String>) -> CliResponse {
    CliResponse::failure(request_id, CliError::new(CliErrorCode::Internal, message))
}

fn render(response: CliResponse, json_output: bool, command: Option<&CliCommand>, ctx: &output::Context) -> ExitCode {
    ExitCode::from(output::write_response(
        &mut std::io::stdout().lock(),
        &mut std::io::stderr().lock(),
        &response,
        json_output,
        command,
        ctx,
    ))
}

fn response_exit_code(response: &CliResponse) -> u8 {
    if response.ok {
        0
    } else {
        match response.error.as_ref().map(|error| error.code) {
            Some(CliErrorCode::Cancelled) => 130,
            Some(CliErrorCode::InvalidArgument) => 2,
            Some(CliErrorCode::Unavailable | CliErrorCode::Indeterminate) => 3,
            _ => 5,
        }
    }
}

fn error_code_name(code: CliErrorCode) -> &'static str {
    match code {
        CliErrorCode::Cancelled => "cancelled",
        CliErrorCode::InvalidArgument => "invalid_argument",
        CliErrorCode::Unavailable => "unavailable",
        CliErrorCode::Indeterminate => "indeterminate",
        CliErrorCode::ResponseTooLarge => "response_too_large",
        CliErrorCode::BackendError => "backend_error",
        CliErrorCode::Internal => "internal",
    }
}

#[cfg(test)]
mod tests;
