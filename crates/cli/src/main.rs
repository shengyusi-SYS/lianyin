#![cfg_attr(
    not(any(target_os = "linux", target_os = "macos", target_os = "windows")),
    allow(dead_code, unused_imports)
)]

use std::{io::Write, process::ExitCode};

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
        CliCommand, CliError, CliErrorCode, CliResponse, CommercialCommand, LibraryCommand, ServiceCommand,
        UpdateCommand, ZoneCommand,
    },
};
use lianyin_share::license::LOCAL_PREVIEW;
use serde_json::json;
use uuid::Uuid;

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
