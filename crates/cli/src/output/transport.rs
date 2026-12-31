use super::*;
use lianyin_local_ipc::contract::PlaybackCommand;
use lianyin_share::structs::{
    invoke::PlaybackReceipt,
    player_state::{OutputFeedback, PlayerState, PreciseSyncFailure, ZoneOutputStatus},
};

pub(super) fn render(lines: &mut Vec<String>, data: &Value, command: &PlaybackCommand, ctx: &Context) -> Result<()> {
    match command {
        PlaybackCommand::PlayResource { .. }
        | PlaybackCommand::PlayFile { .. }
        | PlaybackCommand::PlayUrl { .. }
        | PlaybackCommand::OpenPcm { .. }
        | PlaybackCommand::Input { .. }
        | PlaybackCommand::StopInput { .. } => {
            let request = data.get("request").unwrap_or(data);
            if request.is_null() {
                lines.push(ctx.locale.text("Audio input not found.", "未找到音频输入。").into());
            } else {
                audio_input(lines, decode(request)?, ctx);
            }
        }
        PlaybackCommand::Receiver { .. } => {
            if let Some(connection) = decode::<Option<lianyin_share::structs::invoke::LocalAudioReceiver>>(data)? {
                lines.push(format!(
                    "{}  {}\nBearer {}",
                    connection.target.zone_id, connection.url, connection.token
                ));
            } else {
                lines.push(
                    ctx.locale
                        .text("Local audio reception is off.", "已关闭本机音频接收。")
                        .into(),
                );
            }
        }
        PlaybackCommand::Inputs { .. } => {
            let inputs: lianyin_share::structs::audio_input::ZoneAudioInputs = decode(data)?;
            super::playback::mixing(lines, inputs.mixing, ctx);
            if !inputs.latency_muted_outputs.is_empty() {
                let outputs = inputs.latency_muted_outputs.join(", ");
                lines.push(message!(
                    ctx,
                    "Temporarily muted: {outputs}",
                    "暂时静音的输出：{outputs}"
                ));
            }
            if inputs.background.is_none() && inputs.overlay.is_none() {
                lines.push(ctx.locale.text("No active audio inputs.", "当前没有音频输入。").into());
            }
            for input in inputs.background.into_iter().chain(inputs.overlay) {
                audio_input(lines, input, ctx);
            }
        }
        PlaybackCommand::Status { .. } => status(lines, data, ctx)?,
        PlaybackCommand::Collections(_) => {
            super::music::collections(lines, data, ctx)?;
            page_footer(lines, data, &CliCommand::Playback(command.clone()), ctx)?;
        }
        PlaybackCommand::CollectionTracks { .. } => {
            super::queue::tracks(lines, data, ctx)?;
            page_footer(lines, data, &CliCommand::Playback(command.clone()), ctx)?;
        }
        PlaybackCommand::Order { mode } => {
            let outcome: lianyin_share::structs::zone_control::ZoneQueueEditOutcome = decode(data)?;
            let commit = outcome
                .receipt
                .result
                .as_ref()
                .map_err(|error| anyhow!(error.to_string()))?;
            let mode = match mode {
                lianyin_share::structs::player_state::PlaybackOrderMode::Shuffle => "shuffle",
                lianyin_share::structs::player_state::PlaybackOrderMode::Sequential => "sequential",
            };
            lines.push(message!(ctx, "Mode: {}", "模式：{}", label(ctx, mode)));
            lines.push(message!(
                ctx,
                "Region: {}",
                "区域：{}",
                outcome.receipt.queue.target.zone_id
            ));
            lines.push(message!(
                ctx,
                "Host: {}",
                "承载端：{}",
                outcome.receipt.queue.target.host_endpoint_id
            ));
            if !commit.changed {
                lines.push(ctx.locale.text("Already set.", "当前已是此设置。").into());
            }
            for issue in outcome.issues {
                lines.push(message!(ctx, "Warning: {}", "提示：{}", issue.reason));
            }
        }
        _ => {
            let receipt: PlaybackReceipt = decode(data)?;
            match receipt {
                PlaybackReceipt::Accepted { target, .. } => {
                    lines.push(message!(ctx, "Accepted · {}", "已受理 · {}", target.zone_id));
                    lines.push(message!(ctx, "Host: {}", "承载端：{}", target.host_endpoint_id));
                }
                PlaybackReceipt::Handled { zone_id } => {
                    let name = ctx.region_names.get(&zone_id).unwrap_or(&zone_id);
                    lines.push(message!(ctx, "Done · {name}", "已完成 · {name}"));
                    if ctx.details && name != &zone_id {
                        lines.push(message!(ctx, "Region ID: {zone_id}", "区域 ID：{zone_id}"));
                    }
                }
                PlaybackReceipt::Prepared { zone_id } => {
                    let name = ctx.region_names.get(&zone_id).unwrap_or(&zone_id);
                    lines.push(message!(ctx, "Playback prepared · {name}", "播放已准备 · {name}"));
                    if ctx.details {
                        lines.push(message!(ctx, "Region: {zone_id}", "区域：{zone_id}"));
                    }
                    ctx.hint(
                        lines,
                        ctx.locale.text("Playback status", "查看播放状态"),
                        ["playback", "status", "--zone", &zone_id],
                    );
                }
                PlaybackReceipt::NoopFrozen => lines.push(
                    ctx.locale
                        .text("No active region; no action taken.", "当前无活动区域，未执行操作。")
                        .into(),
                ),
            }
        }
    }
    Ok(())
}

fn audio_input(
    lines: &mut Vec<String>,
    request: lianyin_share::structs::audio_input::AudioInputRequest,
    ctx: &Context,
) {
    use lianyin_share::structs::audio_input::{AudioInputRequestStatus as Status, AudioInputResult as Result};
    let status = match request.status {
        Status::Preparing => ctx.locale.text("preparing", "准备中").to_owned(),
        Status::Running => ctx.locale.text("playing", "播放中").to_owned(),
        Status::Ended { result } => match result {
            Result::Normal => ctx.locale.text("finished", "已结束").to_owned(),
            Result::Replaced => ctx.locale.text("replaced", "已替换").to_owned(),
            Result::Stopped => ctx.locale.text("stopped", "已停止").to_owned(),
            Result::Failed { failure } => format!("{}: {failure}", ctx.locale.text("failed", "失败")),
            Result::ExecutionFailed { message } => message,
        },
    };
    lines.push(format!("{} · {status} ({})", request.title, request.id));
}

pub(super) fn status(lines: &mut Vec<String>, data: &Value, ctx: &Context) -> Result<()> {
    let Some(player) = data.get("player").filter(|value| !value.is_null()) else {
        lines.push(ctx.locale.text("No active region.", "暂无活动区域。").into());
        if ctx.details {
            field(
                ctx,
                lines,
                ctx.locale.text("Control authority", "控制权"),
                data,
                "/authority",
            );
        }
        return Ok(());
    };
    let first_line = lines.len();
    let state: PlayerState = decode(player)?;
    let queue_background = state.playback_source.as_ref().is_none_or(|source| {
        matches!(
            source.background,
            lianyin_share::structs::player_state::PlaybackBackgroundIdentity::Queue
        )
    });
    let name = super::region_name(data, ctx);
    let phase = if state
        .playback_control
        .as_ref()
        .is_some_and(|control| control.waiting_for_playback)
    {
        ctx.locale.text("preparing", "准备中")
    } else {
        player["playback_state"]
            .as_str()
            .map(|value| label(ctx, value))
            .unwrap_or(ctx.locale.text("idle", "空闲"))
    };
    lines.push(format!("{name} · {phase}"));
    if let Some(target) = data.get("target").filter(|target| !target.is_null()) {
        let target: lianyin_share::structs::zone_control::ZoneTarget = decode(target)?;
        lines.push(message!(
            ctx,
            "Zone: {} · {}",
            "区域：{} · {}",
            target.host_endpoint_id,
            target.zone_id
        ));
    }
    if let Some(title) = state.title.as_deref().filter(|title| !title.is_empty()) {
        let artist = state.artist.as_deref().unwrap_or("");
        lines.push(if artist.is_empty() {
            title.to_owned()
        } else {
            format!("{title} — {artist}")
        });
    }
    let mut summary = Vec::new();
    if let Some(position) = state.playback_position {
        summary.push(format!("{} / {}", time(position.current_ms), time(position.total_ms)));
    }
    if let Some(volume) = state.volume {
        summary.push(message!(
            ctx,
            "Volume: {:.0}%",
            "音量：{:.0}%",
            lianyin_share::volume::gain_to_percent(volume)
        ));
    }
    let mut excluded_details = Vec::new();
    if let Some(sync) = data.get("sync").filter(|value| !value.is_null()) {
        if let Some(value) = sync["source_preference"].as_str() {
            summary.push(label(ctx, value).into());
        }
        if let Some(mode) = sync["transport_preference"].as_str() {
            summary.push(label(ctx, mode).into());
        }
        if let Some(outputs) = sync["participants"].as_array() {
            summary.push(message!(ctx, "{} outputs", "{} 个输出", outputs.len()));
        }
        let excluded = sync["excluded_devices"].as_array().map_or(&[][..], Vec::as_slice);
        let status = ZoneOutputStatus::from_execution(
            sync["execution_active"] == true,
            decode(&sync["sync_failure"])?,
            decode(&sync["sync_state"])?,
            excluded.len(),
        );
        if let Some(message) = output_status_label(status, ctx) {
            summary.push(message.into());
        }
        if !excluded.is_empty() {
            let mut reasons = Vec::with_capacity(excluded.len());
            for device in excluded {
                let reason = match status.feedback(decode(&device["feedback"])?) {
                    Some(OutputFeedback::HeadphonesDisconnected) => {
                        ctx.locale.text("headphones disconnected", "耳机已断开")
                    }
                    Some(OutputFeedback::Preparing) => ctx.locale.text("preparing output", "正在准备输出"),
                    Some(OutputFeedback::Recovering) => ctx.locale.text("recovering", "正在恢复"),
                    None => label(ctx, string(device, "/reason")?),
                };
                reasons.push(reason);
                if ctx.details {
                    let id = string(device, "/device_id")?;
                    excluded_details.push(message!(ctx, "Excluded: {id} · {reason}", "未参与：{id} · {reason}"));
                }
            }
            let reasons = reasons.join(", ");
            summary.push(message!(
                ctx,
                "{} outputs excluded: {reasons}",
                "{} 个输出未参与：{reasons}",
                excluded.len()
            ));
        }
    }
    if !summary.is_empty() {
        lines.push(summary.join(" · "));
    }
    if data["selected_queue_id"].is_string() && data["selected_queue_id"] != player["music_list_id"] {
        if queue_background && let Some(name) = data["playing_queue_name"].as_str() {
            lines.push(message!(ctx, "Playing queue: {name}", "正在播放的队列：{name}"));
        }
        let selected = data["selected_queue_name"]
            .as_str()
            .or_else(|| data["selected_queue_id"].as_str())
            .unwrap_or("");
        lines.push(message!(ctx, "Editing queue: {selected}", "编辑队列：{selected}"));
    }
    if ctx.details {
        for (pointer, en, zh) in [
            ("/zone_id", "Region ID", "区域 ID"),
            ("/authority", "Control authority", "控制权"),
            ("/selected_queue_id", "Selected queue ID", "选中队列 ID"),
        ] {
            field(ctx, lines, ctx.locale.text(en, zh), data, pointer);
        }
        for (pointer, en, zh) in [
            ("/music_id", "Music ID", "歌曲 ID"),
            ("/music_list_id", "Playing queue ID", "播放队列 ID"),
            ("/play_cursor", "Cursor", "播放位置"),
            ("/loop_mode", "Loop", "循环"),
            ("/playback_order_mode", "Order", "顺序"),
        ] {
            if !queue_background
                && matches!(
                    pointer,
                    "/music_list_id" | "/play_cursor" | "/loop_mode" | "/playback_order_mode"
                )
            {
                continue;
            }
            field(ctx, lines, ctx.locale.text(en, zh), player, pointer);
        }
        field(
            ctx,
            lines,
            ctx.locale.text("Outputs", "输出"),
            data,
            "/sync/participants",
        );
        if let Some(path) = data.pointer("/sync/audio_path").filter(|value| !value.is_null()) {
            let path: lianyin_share::structs::player_state::AudioPath = decode(path)?;
            use lianyin_share::structs::player_state::ZoneTransportPreference;
            let supply = match path.supply {
                ZoneTransportPreference::Raw => ctx.locale.text("Original file", "原文件"),
                ZoneTransportPreference::Pcm => "PCM",
                ZoneTransportPreference::Opus => "Opus",
            };
            if let Some(source) = path.source {
                let mut input = Vec::new();
                if let Some(codec) = source.codec {
                    input.push(codec);
                }
                if let Some(bits) = source.bits_per_sample {
                    input.push(format!("{bits} bit"));
                }
                input.push(format!("{} Hz", source.rate_hz));
                input.push(message!(ctx, "{} ch", "{} 声道", source.channels));
                lines.push(message!(ctx, "Source: {}", "音源：{}", input.join(" · ")));
            }
            let mut chain = vec![supply.to_owned()];
            if path.mixing {
                chain.push(ctx.locale.text("mixing", "混音").into());
            }
            if let Some(rate) = path.rate_hz {
                chain.push(format!("{rate} Hz"));
            }
            if let Some(channels) = path.channels {
                chain.push(message!(ctx, "{channels} ch", "{channels} 声道"));
            }
            lines.push(message!(ctx, "Audio path: {}", "音频链路：{}", chain.join(" · ")));
            for output in path.outputs {
                let Some(format) = output.device_format else { continue };
                let mut parts = vec![
                    output.device_id,
                    format.sample_format,
                    format!("{} Hz", format.rate_hz),
                    message!(ctx, "{} ch", "{} 声道", format.channels),
                ];
                if format.resampled {
                    parts.push(ctx.locale.text("resampled", "重采样").into());
                }
                if format.channel_conversion {
                    parts.push(ctx.locale.text("channel mapping", "声道转换").into());
                }
                lines.push(parts.join(" · "));
            }
        }
        lines.extend(excluded_details);
    }
    if let Some(failure) = state.source_failure {
        for notice in failure.notices {
            lines.push(message!(ctx, "Source failed: {}", "来源失败：{}", notice.failure));
        }
    }
    // A remote region can supply names and format labels. Only the status
    // renderer inserts line breaks. Keep the original structured response.
    for line in &mut lines[first_line..] {
        line.retain(lianyin_share::user_text::is_allowed_single_line_character);
    }
    Ok(())
}

fn output_status_label(status: ZoneOutputStatus, ctx: &Context) -> Option<&'static str> {
    use ZoneOutputStatus::*;
    Some(match status {
        Inactive | Active => return None,
        Stabilizing => ctx.locale.text("stabilizing sync", "同步调整中"),
        Failed(PreciseSyncFailure::NoReadyParticipants) => ctx.locale.text("no output is ready", "没有就绪的输出"),
        Failed(PreciseSyncFailure::AllParticipantsFailed) => ctx.locale.text("all outputs failed", "所有输出均不可用"),
        Failed(PreciseSyncFailure::TeardownUnproven) => {
            ctx.locale.text("output shutdown unconfirmed", "无法确认输出已停止")
        }
    })
}

fn time(ms: u64) -> String {
    let seconds = ms / 1000;
    if seconds >= 3600 {
        format!("{}:{:02}:{:02}", seconds / 3600, seconds / 60 % 60, seconds % 60)
    } else {
        format!("{:02}:{:02}", seconds / 60, seconds % 60)
    }
}

pub(super) fn label<'a>(ctx: &Context, value: &'a str) -> &'a str {
    match value {
        "Stopped" => ctx.locale.text("stopped", "已停止"),
        "Buffering" => ctx.locale.text("buffering", "缓冲中"),
        "Playing" => ctx.locale.text("playing", "播放中"),
        "Pausing" => ctx.locale.text("pausing", "暂停中"),
        "Paused" => ctx.locale.text("paused", "已暂停"),
        "Error" => ctx.locale.text("error", "出错"),
        "RepeatQueue" => ctx.locale.text("repeat queue", "列表循环"),
        "RepeatOne" => ctx.locale.text("repeat track", "单曲循环"),
        "OneShotQueue" => ctx.locale.text("play queue once", "列表播放一次"),
        "Sequential" => ctx.locale.text("sequential", "顺序"),
        "Shuffle" => ctx.locale.text("shuffle", "随机"),
        "host_local_first" => ctx.locale.text("Host files first", "主控本地优先"),
        "quality_first" => ctx.locale.text("Quality first", "音质优先"),
        "raw" => ctx.locale.text("Original file preferred", "原文件优先"),
        "pcm" => "PCM",
        "opus" => "Opus",
        "Disabled" => ctx.locale.text("disabled", "未启用"),
        "Degraded" => ctx.locale.text("degraded", "同步降级"),
        "Frozen" => ctx.locale.text("waiting for outputs", "等待输出"),
        "Locked" => ctx.locale.text("synchronized", "已同步"),
        "OccupiedOther" => ctx.locale.text("in use elsewhere", "被其它设备占用"),
        "CapabilityMismatch" => ctx.locale.text("incompatible output", "输出能力不匹配"),
        "PermissionRevoked" => ctx.locale.text("permission revoked", "授权已撤回"),
        "LeaseExpired" => ctx.locale.text("lease expired", "使用权已到期"),
        "RuntimeRouteChanged" => ctx.locale.text("output route changed", "输出连接已变化"),
        "Unavailable" | "RemoteDefaultOutputUnavailable" => ctx.locale.text("unavailable", "不可用"),
        _ => value,
    }
}
