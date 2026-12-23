use std::{future::Future, time::Duration};

use anyhow::{Context, Result};
use lianyin_local_ipc::contract::{
    CatalogUpdateSummary, CliCommand, CliError, CliErrorCode, CliResponse, CommercialCommand, LibraryCommand,
    UpdateCommand,
};
use lianyin_share::structs::catalog_metadata::{CatalogUpdatePhase, CatalogUpdateTarget};
use lianyin_share::structs::library::{RootScanPhase, RootScanStatus};
use serde_json::Value;
use tokio::time::{MissedTickBehavior, interval, sleep};
use uuid::Uuid;

#[derive(Debug)]
pub(super) struct WaitOptions {
    pub timeout: Duration,
    pub expected_id: Option<String>,
}

#[derive(Clone, Debug)]
pub(super) enum Target {
    AudioInput {
        host: Option<lianyin_share::EndpointId>,
        zone: String,
        id: Uuid,
        until_end: bool,
    },
    Update(CatalogUpdateTarget),
    LocalScan(String),
    AssistedActivation,
}

impl Target {
    pub(super) fn command(&self) -> CliCommand {
        match self {
            Self::AudioInput { host, zone, id, .. } => {
                CliCommand::Playback(lianyin_local_ipc::contract::PlaybackCommand::Input {
                    host: *host,
                    zone: zone.clone(),
                    id: *id,
                })
            }
            Self::AssistedActivation => CliCommand::Commercial(CommercialCommand::ActivationStatus),
            Self::Update(target) => CliCommand::Update(UpdateCommand::Status { target: target.clone() }),
            Self::LocalScan(library_id) => CliCommand::Library(LibraryCommand::ScanStatus {
                library_id: Some(library_id.clone()),
                cursor: None,
                limit: 50,
            }),
        }
    }

    fn read(&self, data: Option<&Value>, ctx: &super::output::Context) -> Result<Option<Observation>> {
        let data = data.cloned().unwrap_or(Value::Null);
        match self {
            Self::AudioInput { until_end, .. } => {
                use lianyin_share::structs::audio_input::{
                    AudioInputRequest, AudioInputRequestStatus as Status, AudioInputResult,
                };
                let Some(request) = serde_json::from_value::<Option<AudioInputRequest>>(data)? else {
                    return Ok(None);
                };
                let progress = match &request.status {
                    Status::Preparing => ctx.locale.text("Preparing audio…", "正在准备音频…"),
                    Status::Running => ctx.locale.text("Playing audio…", "正在播放音频…"),
                    Status::Ended { .. } => ctx.locale.text("Audio input ended.", "音频输入已结束。"),
                };
                let exit = match request.status {
                    Status::Preparing => None,
                    Status::Running => (!until_end).then_some(0),
                    Status::Ended {
                        result: AudioInputResult::Normal,
                    } => Some(0),
                    Status::Ended { .. } => Some(5),
                };
                Ok(Some(Observation {
                    id: request.id.to_string(),
                    exit,
                    progress: progress.into(),
                }))
            }
            Self::AssistedActivation => {
                use lianyin_share::structs::commercial_authorization::{
                    AssistedActivationPhase, AssistedActivationView,
                };
                let view: AssistedActivationView = serde_json::from_value(data)?;
                let Some(operation) = view.outgoing else {
                    return Ok(None);
                };
                let exit = match operation.phase {
                    AssistedActivationPhase::Installed => Some(0),
                    AssistedActivationPhase::Failed => Some(5),
                    _ => None,
                };
                Ok(Some(Observation {
                    id: operation.operation_id.to_string(),
                    exit,
                    progress: super::locale::message!(
                        ctx,
                        "Activation via {}: {}.",
                        "通过 {} 代激活：{}。",
                        operation.display_name,
                        super::locale::activation_phase(ctx.locale, operation.phase)
                    ),
                }))
            }
            Self::Update(_) => {
                let Some(view) = serde_json::from_value::<Option<CatalogUpdateSummary>>(data)? else {
                    return Ok(None);
                };
                let exit = match view.phase {
                    CatalogUpdatePhase::Fetching => None,
                    CatalogUpdatePhase::Reviewing => Some(4),
                    CatalogUpdatePhase::Finished if !view.is_partial() => Some(0),
                    CatalogUpdatePhase::Finished | CatalogUpdatePhase::Aborted => Some(5),
                };
                Ok(Some(Observation {
                    progress: super::locale::message!(
                        ctx,
                        "Update {}: {:?}; obtained {}, failed {}.",
                        "更新 {}：{:?}；已读取 {}，失败 {}。",
                        view.operation_id,
                        view.phase,
                        view.counts.obtained,
                        view.counts.failed
                    ),
                    id: view.operation_id,
                    exit,
                }))
            }
            Self::LocalScan(_) => {
                let status: RootScanStatus = serde_json::from_value(data)?;
                let Some(activity) = status.activity else {
                    return Ok(None);
                };
                let exit = match activity.phase {
                    RootScanPhase::Enumerating | RootScanPhase::Stopping | RootScanPhase::Scraping => None,
                    RootScanPhase::Finished => {
                        let result = activity.result.context("settled scan has no retained result")?;
                        Some(
                            if activity.scan_stopped || activity.scan_failure.is_some() || result.failed_count > 0 {
                                5
                            } else {
                                0
                            },
                        )
                    }
                };
                Ok(Some(Observation {
                    progress: super::locale::message!(
                        ctx,
                        "Scan {}: {:?}; enumeration stopped: {}; current content {} total, {} completed, {} failed.",
                        "扫描 {}：{:?}；枚举已停止：{}；当前内容共 {}，完成 {}，失败 {}。",
                        activity.activity_id,
                        activity.phase,
                        activity.scan_stopped,
                        status.snapshot.total_count,
                        status.snapshot.completed_count,
                        status.snapshot.failed_count
                    ),
                    id: activity.activity_id,
                    exit,
                }))
            }
        }
    }
}

// Client-side interpretation only; the original query envelope is returned.
struct Observation {
    id: String,
    exit: Option<u8>,
    progress: String,
}

pub(super) struct WaitResult {
    pub response: CliResponse,
    pub exit: u8,
    pub bound_id: Option<String>,
}

/// Production command entry; JSON and interactive flows share the observer.
pub(super) async fn run(
    ctx: &super::output::Context,
    request_id: String,
    target: Target,
    options: WaitOptions,
    json: bool,
) -> WaitResult {
    use std::io::Write;
    observe(
        ctx,
        request_id,
        target,
        options,
        super::send_cli_command,
        tokio::signal::ctrl_c(),
        |progress| {
            if !json {
                let _ = writeln!(std::io::stderr().lock(), "{progress}");
            }
        },
    )
    .await
}

pub(super) async fn observe<F, R, I, P>(
    ctx: &super::output::Context,
    request_id: String,
    target: Target,
    options: WaitOptions,
    mut send: F,
    interrupted: I,
    mut progress: P,
) -> WaitResult
where
    F: FnMut(String, CliCommand) -> R,
    R: Future<Output = CliResponse>,
    I: Future<Output = std::io::Result<()>>,
    P: FnMut(&str),
{
    let deadline = sleep(options.timeout);
    tokio::pin!(deadline, interrupted);
    let mut ticks = interval(Duration::from_secs(1));
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut expected_id = options.expected_id;
    let mut last_progress = None;
    loop {
        // One short read at a time. Dropping this future never sends a mutation.
        let response = tokio::select! {
            _ = &mut deadline => return ended(&request_id, expected_id.as_deref(), "Observation timed out", 3),
            signal = &mut interrupted => return match signal {
                Ok(()) => ended(&request_id, expected_id.as_deref(), "Observation interrupted", 130),
                Err(error) => WaitResult {
                    bound_id: expected_id,
                    response: super::internal_failure(request_id, format!("could not observe Ctrl-C: {error}")),
                    exit: 5,
                },
            },
            response = async {
                ticks.tick().await;
                send(Uuid::now_v7().to_string(), target.command()).await
            } => response,
        };
        if !response.ok {
            return WaitResult {
                bound_id: expected_id,
                exit: super::response_exit_code(&response),
                response,
            };
        }
        let view = match target.read(response.data.as_ref(), ctx) {
            Ok(view) => view,
            Err(error) => {
                return WaitResult {
                    bound_id: expected_id,
                    response: super::internal_failure(request_id, format!("invalid status response: {error}")),
                    exit: 5,
                };
            }
        };
        let Some(view) = view else {
            return ended(&request_id, expected_id.as_deref(), "No recent activity was found", 3);
        };
        if let Some(expected) = &expected_id {
            if expected != &view.id {
                return ended(
                    &request_id,
                    Some(expected),
                    "A newer activity has replaced this result",
                    3,
                );
            }
        } else {
            expected_id = Some(view.id.clone());
        }
        if let Some(exit) = view.exit {
            // Keep the original query envelope; the CLI exit describes the wait outcome.
            return WaitResult {
                response,
                exit,
                bound_id: expected_id,
            };
        }
        if last_progress.as_ref() != Some(&view.progress) {
            progress(&view.progress);
        }
        last_progress = Some(view.progress);
    }
}

fn ended(request_id: &str, expected_id: Option<&str>, reason: &str, exit: u8) -> WaitResult {
    WaitResult {
        bound_id: expected_id.map(str::to_owned),
        response: CliResponse::failure(
            request_id,
            CliError::new(
                CliErrorCode::Unavailable,
                format!("{reason} ({})", expected_id.unwrap_or("current activity")),
            ),
        ),
        exit,
    }
}

#[cfg(test)]
#[path = "wait/tests.rs"]
mod tests;

#[path = "wait/submission.rs"]
mod submission;
pub(super) use submission::{finish_review, observe_submission, receipts, resume};
