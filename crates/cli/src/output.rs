use std::io::Write;

use super::locale::message;
use anyhow::{Result, anyhow};
use lianyin_local_ipc::contract::{
    CliCommand, CliError, CliErrorCode, CliResponse, CommercialCommand, LibraryCommand, PlaybackCommand, QueueCommand,
    ServiceCommand, SetupCommand, SourceCommand, SubscriptionCommand, UpdateCommand, ZoneCommand,
};
use lianyin_share::structs::{library::LibraryRetention, settings::AudioRetention};
use serde::de::DeserializeOwned;
use serde_json::Value;
use serde_json::json;

#[path = "output/access.rs"]
mod access;
#[path = "output/account.rs"]
mod account;
#[path = "output/catalog.rs"]
mod catalog;
#[path = "output/command_line.rs"]
mod command_line;
pub(super) use command_line::Context;
use command_line::{page_footer, target_words};

#[path = "output/control.rs"]
mod control;
#[path = "output/music.rs"]
mod music;
#[path = "output/playback.rs"]
mod playback;
#[path = "output/queue.rs"]
mod queue;
#[path = "output/transport.rs"]
mod transport;
#[path = "output/update.rs"]
mod update;
#[path = "output/zone_members.rs"]
mod zone_members;

#[cfg(test)]
#[path = "output/tests.rs"]
mod tests;

pub(super) fn pairing_code_for_display(code: &str) -> String {
    code.split_at_checked(3)
        .map_or_else(|| code.to_owned(), |(first, last)| format!("{first} {last}"))
}

pub(super) fn write_update_summary(
    stdout: &mut impl Write,
    view: &lianyin_local_ipc::contract::CatalogUpdateSummary,
    ctx: &Context,
) -> Result<()> {
    let mut lines = Vec::new();
    update::summary(&mut lines, view, ctx);
    for line in lines {
        writeln!(stdout, "    {line}")?;
    }
    Ok(())
}

pub(super) fn write_update_review(stdout: &mut impl Write, data: &Value, ctx: &Context) -> Result<()> {
    let name = data["display_name"]
        .as_str()
        .ok_or_else(|| anyhow!("missing update name"))?;
    let mut lines = vec![format!("{}: {name}", ctx.locale.text("Review changes", "确认资料变化"))];
    update::differences(&mut lines, data, ctx)?;
    writeln!(stdout, "{}", lines.join("\n"))?;
    Ok(())
}

pub(super) fn write_wait_result(
    stdout: &mut impl Write,
    stderr: &mut impl Write,
    result: &super::wait::WaitResult,
    json_output: bool,
    command: &CliCommand,
    ctx: &Context,
) -> u8 {
    let written = write_response(stdout, stderr, &result.response, json_output, Some(command), ctx);
    if !json_output && !result.response.ok && written != 5 {
        if writeln!(
            stderr,
            "{}: {}",
            ctx.locale.text("Check", "查看状态"),
            recovery(Some(command), ctx)
        )
        .is_err()
        {
            return 5;
        }
    }
    // Preserve failures to render/write; otherwise use the observation outcome,
    // including Ctrl-C (130) instead of its generic unavailable classification.
    if written == 5 { written } else { result.exit }
}

pub(super) fn write_playback_status(out: &mut impl Write, data: &Value, ctx: &Context) -> Result<()> {
    let mut lines = Vec::new();
    transport::status(&mut lines, data, ctx)?;
    writeln!(out, "{}", lines.join("\n"))?;
    Ok(())
}

pub(super) fn region_name(data: &Value, ctx: &Context) -> String {
    let name = data["name"]
        .as_str()
        .unwrap_or(ctx.locale.text("Current region", "当前区域"));
    match (data["name_ambiguous"].as_bool(), data["zone_id"].as_str()) {
        (Some(true), Some(id)) => format!("{name} ({id})"),
        _ => name.to_owned(),
    }
}

// The binary owns presentation; the response remains the backend's result.
pub(super) fn write_response(
    stdout: &mut impl Write,
    stderr: &mut impl Write,
    response: &CliResponse,
    json_output: bool,
    command: Option<&CliCommand>,
    ctx: &Context,
) -> u8 {
    let exit = super::response_exit_code(response);
    let result = if json_output {
        serde_json::to_string(response)
            .map_err(std::io::Error::other)
            .and_then(|output| writeln!(stdout, "{output}"))
    } else if let Some(data) = &response.data {
        human(data, command, ctx)
            .map_err(|error| std::io::Error::other(format!("invalid CLI result: {error}")))
            .and_then(|output| writeln!(stdout, "{output}"))
    } else if let Some(error) = &response.error {
        if let Some(hint) = &error.source_sharing {
            let mut lines = Vec::new();
            source_sharing_hint(&mut lines, hint, ctx);
            if writeln!(stderr, "{}", lines.join("\n")).is_err() {
                return 5;
            }
        }
        let translated = if ctx.locale == super::preferences::Locale::Chinese {
            chinese_error(error, command)
        } else {
            None
        };
        if let Some(message) = translated {
            if writeln!(stderr, "{message}").is_err() {
                return 5;
            }
        } else if ctx.locale == super::preferences::Locale::Chinese {
            let explanation = match error.code {
                CliErrorCode::Cancelled
                    if matches!(
                        command,
                        Some(CliCommand::Commercial(CommercialCommand::LoginPoll { .. }))
                    ) =>
                {
                    "已结束等待，登录请求仍在进行。"
                }
                CliErrorCode::Cancelled if matches!(command, Some(CliCommand::Queue(_))) => "队列操作已取消。",
                CliErrorCode::Cancelled if matches!(command, Some(CliCommand::Playback(_))) => {
                    "播放请求已被后续操作取代。"
                }
                CliErrorCode::Cancelled => "已结束等待。",
                CliErrorCode::InvalidArgument if matches!(command, Some(CliCommand::Output(_))) => {
                    "无法使用此输出，请检查输出和设置。"
                }
                CliErrorCode::InvalidArgument
                    if matches!(command, Some(CliCommand::Zone(ZoneCommand::RemoveOutput { .. }))) =>
                {
                    "无法确定区域或输出，请检查名称和 ID。"
                }
                CliErrorCode::InvalidArgument => "参数有误，请按命令帮助调整。",
                CliErrorCode::Unavailable => "当前无法连接或等待已结束。",
                CliErrorCode::Indeterminate => "尚未确认操作结果，请先查询当前状态。",
                CliErrorCode::ResponseTooLarge => "结果过多，请缩小查询范围或每页数量。",
                CliErrorCode::BackendError => "操作未完成，原因如下。",
                CliErrorCode::Internal => "处理命令时发生错误，详情如下。",
            };
            if writeln!(stderr, "{explanation}").is_err() {
                return 5;
            }
        }
        let technical = if translated.is_none() || ctx.details {
            writeln!(stderr, "{}: {}", super::error_code_name(error.code), error.message)
        } else {
            Ok(())
        };
        technical.and_then(|_| {
            if error.code == CliErrorCode::Indeterminate {
                let check = match &error.details {
                    Some(lianyin_local_ipc::contract::CliErrorDetails::ZoneQueueEdit { queue, .. }) => ctx.command([
                        "queue",
                        "tracks",
                        &queue.queue_id,
                        "--zone",
                        &queue.target.zone_id,
                        "--host",
                        &queue.target.host_endpoint_id.to_string(),
                    ]),
                    Some(lianyin_local_ipc::contract::CliErrorDetails::ZoneWorkspaceEdit { target, .. }) => ctx
                        .command([
                            "queue",
                            "list",
                            "--zone",
                            &target.zone_id,
                            "--host",
                            &target.host_endpoint_id.to_string(),
                        ]),
                    _ => recovery(command, ctx),
                };
                writeln!(
                    stderr,
                    "{}\n{}",
                    ctx.locale
                        .text("Result unknown. Check the current state:", "结果未知。请查询当前状态："),
                    check
                )
            } else if error.code == CliErrorCode::Unavailable {
                writeln!(
                    stderr,
                    "{}: {}",
                    ctx.locale.text("Service status", "查看服务状态"),
                    ctx.command(["service", "status"])
                )
            } else if error.code == CliErrorCode::BackendError
                && error.message.starts_with("Unknown or reserved device id: ")
            {
                let selection = match command {
                    Some(CliCommand::Zone(ZoneCommand::Create { name, .. })) => {
                        Some(ctx.command(["zone", "create", name]))
                    }
                    Some(CliCommand::Zone(ZoneCommand::AddOutput { zone, .. })) => {
                        Some(ctx.command(["zone", "add-output", zone]))
                    }
                    _ => None,
                };
                match selection {
                    Some(selection) => writeln!(
                        stderr,
                        "{}: {selection}",
                        ctx.locale.text("Select an output", "选择输出")
                    ),
                    None => Ok(()),
                }
            } else if let (CliErrorCode::InvalidArgument, Some(CliCommand::Output(output))) = (error.code, command) {
                let missing =
                    error.message.starts_with("Output ") && error.message.ends_with(" was not found; use output list.");
                let needs_other = matches!(
                    error.message.as_str(),
                    "Configure this output on its owning device." | "This output is not occupied by another device."
                );
                match super::audio_output::selection_command(output, ctx).filter(|_| missing || needs_other) {
                    Some(selection) => writeln!(
                        stderr,
                        "{}: {selection}",
                        ctx.locale.text("Select an output", "选择输出")
                    ),
                    None => Ok(()),
                }
            } else if let (
                CliErrorCode::InvalidArgument,
                Some(CliCommand::Zone(ZoneCommand::RemoveOutput { zone, .. })),
            ) = (error.code, command)
            {
                if error.message == "Output is not in this region; select an output or quote the complete output ID." {
                    writeln!(
                        stderr,
                        "{}: {}",
                        ctx.locale.text("Select an output", "选择输出"),
                        ctx.command(["zone", "remove-output", zone])
                    )
                } else {
                    writeln!(
                        stderr,
                        "{}: {}",
                        ctx.locale.text("Regions", "查看区域"),
                        ctx.command(["zone", "list"])
                    )
                }
            } else {
                Ok(())
            }
        })
    } else {
        Ok(())
    };
    if let Err(error) = result {
        let _ = writeln!(stderr, "failed to write CLI response: {error}");
        return 5;
    }
    exit
}

fn chinese_error(error: &CliError, command: Option<&CliCommand>) -> Option<&'static str> {
    if error.code == CliErrorCode::Cancelled && matches!(command, Some(CliCommand::Service(_))) {
        return Some("已结束等待，可用 service status 查看宿主状态。");
    }
    let message = error.message.as_str();
    if error.code == CliErrorCode::BackendError && message.starts_with("Unknown or reserved device id: ") {
        return Some("未找到该输出，请重新选择。");
    }
    if error.code == CliErrorCode::InvalidArgument
        && message.starts_with("Output ")
        && message.ends_with(" was not found; use output list.")
    {
        return Some("未找到该输出，请重新选择。");
    }
    if error.code == CliErrorCode::InvalidArgument
        && message.starts_with("Region ")
        && message.ends_with(" was not found; use zone list.")
    {
        return Some("未找到该区域，请查看区域列表。");
    }
    match message {
        "Audio source not found." => Some("未找到音源。"),
        "Several sources have this name. Choose an ID from resource list." => {
            Some("有多个同名音源，请从 resource list 选择 ID。")
        }
        "Choose a playback zone." => Some("请选择播放区域。"),
        "Configure this output on its owning device." => Some("请在输出所属设备上修改设置。"),
        "This output is not occupied by another device." => Some("此输出未被其他设备占用。"),
        "Delay must be between 0 and 5000 milliseconds." => Some("延迟须为 0—5000 毫秒。"),
        "Output is not in this region; select an output or quote the complete output ID." => {
            Some("该输出不在此区域中，请重新选择或给完整 ID 加引号。")
        }
        "No queue is selected; use queue list and queue select." => Some("尚未选择队列，请先选择队列。"),
        _ => None,
    }
}

fn human(data: &Value, command: Option<&CliCommand>, ctx: &Context) -> Result<String> {
    let mut lines = Vec::new();
    match command {
        Some(CliCommand::Playback(command)) => transport::render(&mut lines, data, command, ctx)?,
        Some(CliCommand::Queue(command)) => queue::render(&mut lines, data, command, ctx)?,
        Some(command @ (CliCommand::Output(_) | CliCommand::Zone(_))) => {
            playback::render(&mut lines, data, command, ctx)?
        }
        Some(CliCommand::Music(command)) => music::music(&mut lines, data, command, ctx)?,
        Some(CliCommand::Playlist(command)) => music::playlist(&mut lines, data, command, ctx)?,
        Some(CliCommand::Resource(command)) => catalog::resources(&mut lines, data, command, ctx)?,
        Some(CliCommand::Source(command)) => catalog::source(&mut lines, data, command, ctx)?,
        Some(CliCommand::Library(command)) => catalog::library(&mut lines, data, command, ctx)?,
        Some(CliCommand::Subscription(command)) => catalog::subscription(&mut lines, data, command, ctx)?,
        Some(CliCommand::Update(command)) => update::render(&mut lines, data, command, ctx)?,
        Some(CliCommand::Commercial(command)) => account::render(&mut lines, data, command, ctx)?,
        Some(command) => control::render(&mut lines, data, command, ctx)?,
        None => record(ctx, &mut lines, data),
    }
    if let Some(hint) = data.get("source_sharing").filter(|hint| !hint.is_null()) {
        source_sharing_hint(&mut lines, &decode(hint)?, ctx);
    }
    Ok(lines.join("\n"))
}

fn source_sharing_hint(
    lines: &mut Vec<String>,
    hint: &lianyin_share::structs::zone_control::ZoneSourceSharingHint,
    ctx: &Context,
) {
    lines.push(message!(
        ctx,
        "Added; some local sources may be unreadable by {}.",
        "已加入，部分本机来源可能无法被 {} 读取。",
        hint.host_name
    ));
    if hint.missing_permissions {
        lines.push(
            ctx.locale
                .text(
                    "Open Network settings and allow this host to read metadata and stream audio.",
                    "请在网络设置中允许该承载端读取资料和播放音频。",
                )
                .into(),
        );
    }
    if hint.unshared_music_count > 0 {
        lines.push(message!(
            ctx,
            "{} tracks are not shared. Open Library / Playlists sharing settings.",
            "{} 首歌曲尚未共享，请前往曲库／歌单共享设置。",
            hint.unshared_music_count
        ));
    }
}

fn decode<T: DeserializeOwned>(data: &Value) -> Result<T> {
    Ok(serde_json::from_value(data.clone())?)
}

fn required<'a>(data: &'a Value, pointer: &str) -> Result<&'a Value> {
    data.pointer(pointer)
        .filter(|value| !value.is_null())
        .ok_or_else(|| anyhow!("missing {pointer}"))
}

fn string<'a>(data: &'a Value, pointer: &str) -> Result<&'a str> {
    required(data, pointer)?
        .as_str()
        .ok_or_else(|| anyhow!("expected text at {pointer}"))
}

fn array<'a>(data: &'a Value, pointer: &str) -> Result<&'a [Value]> {
    required(data, pointer)?
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| anyhow!("expected list at {pointer}"))
}

fn text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Bool(value) => if *value { "yes" } else { "no" }.into(),
        Value::Null => "none".into(),
        _ => value.to_string(),
    }
}

fn field(ctx: &Context, lines: &mut Vec<String>, label: &str, data: &Value, pointer: &str) {
    if let Some(value) = data.pointer(pointer).filter(|value| !value.is_null()) {
        lines.push(format!("{label}: {}", display_value(ctx, value)));
    }
}

fn display_value(ctx: &Context, value: &Value) -> String {
    match value {
        Value::Bool(true) => ctx.locale.text("yes", "是").into(),
        Value::Bool(false) => ctx.locale.text("no", "否").into(),
        Value::Null => ctx.locale.text("none", "无").into(),
        _ => text(value),
    }
}

fn retention_label(ctx: &Context, value: AudioRetention) -> &'static str {
    match value {
        AudioRetention::Direct => ctx.locale.text("Read directly", "直接读取"),
        AudioRetention::Cache => ctx.locale.text("Cache", "缓存"),
        AudioRetention::Save => ctx.locale.text("Save to main library", "保存到主库"),
    }
}

fn root_retention(ctx: &Context, lines: &mut Vec<String>, policy: LibraryRetention) {
    let label = retention_label(ctx, policy.effective());
    let value = match policy.selected {
        Some(_) => label.to_owned(),
        None => message!(ctx, "Default ({label})", "跟随默认（{label}）"),
    };
    lines.push(message!(ctx, "Playback retention: {value}", "播放留存：{value}"));
    if policy.effective() == AudioRetention::Save && policy.main_shared {
        lines.push(
            ctx.locale
                .text("Saved files are shared with the main library.", "保存后随主库共享。")
                .into(),
        );
    }
}

// Small control results retain their fields, without a JSON envelope or table
// padding. Large collections have explicit projections below.
fn record(ctx: &Context, lines: &mut Vec<String>, data: &Value) {
    if let Some(fields) = data.as_object() {
        for (key, value) in fields {
            if key == "retention"
                && let Ok(policy) = decode::<LibraryRetention>(value)
            {
                root_retention(ctx, lines, policy);
                continue;
            }
            let label = match key.as_str() {
                "display_name" => ctx.locale.text("display name", "显示名称"),
                "endpoint_id" => ctx.locale.text("endpoint id", "设备 ID"),
                "device_type" => ctx.locale.text("device type", "设备类型"),
                "public_key" => ctx.locale.text("public key", "公钥"),
                "level" => ctx.locale.text("level", "日志等级"),
                "library_id" => ctx.locale.text("library id", "曲库 ID"),
                "shared" => ctx.locale.text("shared", "共享"),
                "auto_update" => ctx.locale.text("auto update", "自动更新"),
                "watch" => ctx.locale.text("watch", "监听文件变化"),
                "network_mount" => ctx.locale.text("network mount", "网络挂载"),
                "auto_watch" => ctx.locale.text("automatic watching", "自动监听"),
                "watch_supported" => ctx.locale.text("watch supported", "支持监听"),
                "basic_mode" => ctx.locale.text("basic mode", "基础扫描"),
                "locale" => ctx.locale.text("locale", "语言"),
                _ => key,
            };
            if value.is_object() {
                lines.push(format!("{}:", label.replace('_', " ")));
                let mut nested = Vec::new();
                record(ctx, &mut nested, value);
                lines.extend(nested.into_iter().map(|line| format!("  {line}")));
            } else {
                lines.push(format!("{}: {}", label.replace('_', " "), display_value(ctx, value)));
            }
        }
    } else {
        lines.push(text(data));
    }
}

fn recovery(command: Option<&CliCommand>, ctx: &Context) -> String {
    if let Some(CliCommand::Playback(
        PlaybackCommand::Status {
            zone: Some(zone),
            host: Some(host),
        }
        | PlaybackCommand::Resume {
            zone: Some(zone),
            host: Some(host),
        }
        | PlaybackCommand::Pause {
            zone: Some(zone),
            host: Some(host),
        }
        | PlaybackCommand::Stop {
            zone: Some(zone),
            host: Some(host),
        }
        | PlaybackCommand::Toggle {
            zone: Some(zone),
            host: Some(host),
        }
        | PlaybackCommand::Next {
            zone: Some(zone),
            host: Some(host),
        }
        | PlaybackCommand::Previous {
            zone: Some(zone),
            host: Some(host),
        }
        | PlaybackCommand::Seek {
            zone: Some(zone),
            host: Some(host),
            ..
        }
        | PlaybackCommand::Volume {
            zone: Some(zone),
            host: Some(host),
            ..
        }
        | PlaybackCommand::Loop {
            zone: Some(zone),
            host: Some(host),
            ..
        },
    )) = command
    {
        return ctx.command(["playback", "status", "--zone", zone, "--host", &host.to_string()]);
    }
    let args: Vec<&str> = match command {
        Some(CliCommand::Playback(
            PlaybackCommand::Resume { zone: Some(zone), .. }
            | PlaybackCommand::Pause { zone: Some(zone), .. }
            | PlaybackCommand::Stop { zone: Some(zone), .. }
            | PlaybackCommand::Toggle { zone: Some(zone), .. }
            | PlaybackCommand::Next { zone: Some(zone), .. }
            | PlaybackCommand::Previous { zone: Some(zone), .. }
            | PlaybackCommand::Seek { zone: Some(zone), .. }
            | PlaybackCommand::Volume { zone: Some(zone), .. }
            | PlaybackCommand::Status { zone: Some(zone), .. },
        )) => vec!["playback", "status", "--zone", zone],
        Some(CliCommand::Playback(_)) => vec!["playback", "status"],
        Some(CliCommand::Queue(
            QueueCommand::Add {
                queue_id: Some(queue), ..
            }
            | QueueCommand::Remove {
                queue_id: Some(queue), ..
            }
            | QueueCommand::Move {
                queue_id: Some(queue), ..
            }
            | QueueCommand::Tracks {
                queue_id: Some(queue), ..
            },
        )) => vec!["queue", "tracks", queue],
        Some(CliCommand::Queue(QueueCommand::Copy { zone, .. } | QueueCommand::List { zone: Some(zone), .. })) => {
            vec!["queue", "list", "--zone", zone]
        }
        Some(CliCommand::Queue(_)) => vec!["queue", "list"],
        Some(CliCommand::Output(_)) => vec!["output", "list"],
        Some(CliCommand::Zone(_)) => vec!["zone", "list"],
        Some(CliCommand::Library(LibraryCommand::ScanStop {
            library_id,
            activity_id,
        })) => vec![
            "library",
            "scan-wait",
            "--library-id",
            library_id,
            "--activity-id",
            activity_id,
        ],
        Some(CliCommand::Library(
            LibraryCommand::Scan { library_id }
            | LibraryCommand::ScanStatus {
                library_id: Some(library_id),
                ..
            },
        )) => vec!["library", "scan-status", "--library-id", library_id],
        Some(CliCommand::Library(LibraryCommand::ScanAll)) => vec!["library", "scan-status"],
        Some(
            CliCommand::Library(
                LibraryCommand::SetScanPolicy { library_id, .. }
                | LibraryCommand::SetAutoUpdate { library_id, .. }
                | LibraryCommand::SetShared { library_id, .. }
                | LibraryCommand::Remove { library_id },
            )
            | CliCommand::Subscription(SubscriptionCommand::Remove { library_id }),
        ) => vec!["library", "list", "--id", library_id],
        Some(CliCommand::Library(_) | CliCommand::Subscription(_)) => vec!["library", "list"],
        Some(CliCommand::Source(SourceCommand::UpdateAuth(params))) => {
            vec!["source", "browse", "--source-id", &params.source_id]
        }
        Some(CliCommand::Source(_)) => vec!["source", "list"],
        Some(CliCommand::Resource(_)) => vec!["resource", "list"],
        Some(CliCommand::Update(
            UpdateCommand::Start { target } | UpdateCommand::Status { target } | UpdateCommand::Diff { target, .. },
        )) => {
            let Ok([flag, id]) = target_words(target) else {
                return ctx.command(["zone", "list"]);
            };
            vec!["update", "status", flag, id]
        }
        Some(CliCommand::Update(_)) => vec!["update", "status", "--help"],
        Some(CliCommand::Pair(_) | CliCommand::Access(_)) => vec!["access", "pending"],
        Some(CliCommand::Node(_)) => vec!["node", "list"],
        Some(CliCommand::Commercial(
            lianyin_local_ipc::contract::CommercialCommand::ActivationStart { .. }
            | lianyin_local_ipc::contract::CommercialCommand::ActivationStatus
            | lianyin_local_ipc::contract::CommercialCommand::ActivationCancel { .. },
        )) => vec!["account", "activation", "status"],
        Some(CliCommand::Commercial(_)) => vec!["account", "status"],
        Some(CliCommand::Settings(_)) => vec!["settings", "status"],
        Some(CliCommand::Setup(SetupCommand::Complete { .. })) => vec!["service", "status"],
        Some(CliCommand::Setup(_)) => vec!["setup", "status"],
        Some(CliCommand::Service(ServiceCommand::LogLevel { .. })) => vec!["service", "log-level"],
        Some(CliCommand::Network(_)) => vec!["network", "status"],
        Some(CliCommand::Music(lianyin_local_ipc::contract::MusicCommand::SetLiked { music_id, .. })) => {
            vec!["music", "liked", music_id.as_str()]
        }
        Some(CliCommand::Music(_)) => vec!["library", "list"],
        Some(CliCommand::Playlist(_)) => vec!["playlist", "list"],
        Some(CliCommand::Storage(_)) => vec!["storage", "status"],
        Some(CliCommand::Service(_)) | None => vec!["service", "status"],
    };
    ctx.command(args)
}
