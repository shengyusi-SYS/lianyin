//! File requests outlive the CLI; PCM uses one byte stream and the same status API.

use std::{io::IsTerminal, time::Duration};

use lianyin_local_ipc::contract::{CliCommand, CliError, CliErrorCode, CliResponse, PlaybackCommand};
use lianyin_share::structs::{audio_input::AudioInputRequest, invoke::LocalAudioReceiver};
use tokio_util::io::ReaderStream;

use super::{
    output::Context,
    wait::{self, Target, WaitOptions, WaitResult},
};

pub(super) async fn run(
    command: &CliCommand,
    response: &mut CliResponse,
    no_wait: bool,
    json: bool,
    ctx: &Context,
) -> Option<WaitResult> {
    if !response.ok {
        return None;
    }
    let CliCommand::Playback(command) = command else {
        return None;
    };
    let (request, until_end) = match command {
        PlaybackCommand::PlayResource { .. } | PlaybackCommand::PlayFile { .. } | PlaybackCommand::PlayUrl { .. } => {
            let request = match serde_json::from_value::<AudioInputRequest>(response.data.clone().unwrap_or_default()) {
                Ok(request) => request,
                Err(error) => return Some(failed(response, error.to_string(), CliErrorCode::Internal)),
            };
            (request, false)
        }
        PlaybackCommand::OpenPcm { format, purpose, .. } => {
            let connection =
                match serde_json::from_value::<LocalAudioReceiver>(response.data.take().unwrap_or_default()) {
                    Ok(info) => info,
                    Err(error) => return Some(failed(response, error.to_string(), CliErrorCode::Internal)),
                };
            if std::io::stdin().is_terminal() {
                return Some(failed(
                    response,
                    ctx.locale
                        .text("Pipe PCM audio into this command.", "请通过管道向此命令输入 PCM 音频。")
                        .into(),
                    CliErrorCode::InvalidArgument,
                ));
            }
            let create = async {
                let client = reqwest::Client::builder()
                    .no_proxy()
                    .redirect(reqwest::redirect::Policy::none())
                    .build()?;
                let mut params = serde_json::json!(format);
                params["behavior"] = serde_json::json!(match purpose {
                    lianyin_share::structs::audio_input::AudioInputPurpose::Background => "replace",
                    _ => "overlay",
                });
                let request = client
                    .post(format!("{}/inputs", connection.url))
                    .bearer_auth(&connection.token)
                    .json(&params)
                    .send()
                    .await?
                    .error_for_status()?
                    .json::<AudioInputRequest>()
                    .await?;
                anyhow::Ok((client, request))
            };
            let (client, request) = match create.await {
                Ok(value) => value,
                Err(error) => return Some(failed(response, error.to_string(), CliErrorCode::Unavailable)),
            };
            response.data = Some(serde_json::json!(request));
            let url = format!("{}/inputs/{}", connection.url, request.id);
            let transfer = async {
                client
                    .post(format!("{url}/audio"))
                    .bearer_auth(&connection.token)
                    .header("Content-Type", "application/octet-stream")
                    .body(reqwest::Body::wrap_stream(ReaderStream::new(tokio::io::stdin())))
                    .send()
                    .await?
                    .error_for_status()?;
                anyhow::Ok(())
            };
            let result = tokio::select! {
                result = transfer => result,
                signal = tokio::signal::ctrl_c() => {
                    if signal.is_ok(){
                        let _=client.delete(&url).bearer_auth(&connection.token).send().await;
                        let mut stopped=failed(response,ctx.locale.text("Audio input stopped.", "音频输入已停止。").into(),CliErrorCode::Unavailable);
                        stopped.exit=130;
                        stopped.bound_id=Some(request.id.to_string());
                        return Some(stopped);
                    }
                    Err(anyhow::anyhow!("Could not observe Ctrl-C"))
                }
            };
            if let Err(error) = result {
                // A failed response may follow a successful upload. Query the
                // original ID without replaying or interrupting its tail.
                let latest = async {
                    client
                        .get(&url)
                        .bearer_auth(&connection.token)
                        .send()
                        .await?
                        .error_for_status()?
                        .json::<AudioInputRequest>()
                        .await
                }
                .await;
                let mut outcome = failed(
                    response,
                    format!("{} ({})", error, request.id),
                    CliErrorCode::Unavailable,
                );
                outcome.bound_id = Some(request.id.to_string());
                outcome.response.data = response.data.clone();
                if let Ok(current) = latest {
                    use lianyin_share::structs::audio_input::{AudioInputRequestStatus, AudioInputResult};
                    if let AudioInputRequestStatus::Ended { result } = &current.status {
                        outcome.exit = if matches!(result, AudioInputResult::Normal) {
                            0
                        } else {
                            5
                        };
                        outcome.response =
                            CliResponse::success(response.request_id.clone(), serde_json::json!(current));
                    } else {
                        outcome.response.data = Some(serde_json::json!(current));
                    }
                }
                return Some(outcome);
            }
            (request, true)
        }
        _ => return None,
    };
    if no_wait {
        return None;
    }
    Some(
        wait::run(
            ctx,
            response.request_id.clone(),
            Target::AudioInput {
                host: request.target.map(|target| target.host_endpoint_id),
                zone: request.zone_id,
                id: request.id,
                until_end,
            },
            WaitOptions {
                timeout: Duration::from_secs(30),
                expected_id: Some(request.id.to_string()),
            },
            json,
        )
        .await,
    )
}

fn failed(response: &CliResponse, message: String, code: CliErrorCode) -> WaitResult {
    WaitResult {
        response: CliResponse::failure(response.request_id.clone(), CliError::new(code, message)),
        exit: 5,
        bound_id: None,
    }
}
