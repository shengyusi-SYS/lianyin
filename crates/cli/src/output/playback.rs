use super::*;
use lianyin_local_ipc::contract::{OutputCommand, ZoneCommand};
use lianyin_share::structs::player_state::{AudioDeviceInfoSerializable, ZoneControlAuthoritySnapshot};

pub(super) fn render(lines: &mut Vec<String>, data: &Value, command: &CliCommand, ctx: &Context) -> Result<()> {
    if super::zone_members::render(lines, data, command, ctx)? {
        return Ok(());
    }
    match command {
        CliCommand::Output(OutputCommand::List(_)) => {
            let devices: Vec<AudioDeviceInfoSerializable> = decode(required(data, "/items")?)?;
            let viewer: lianyin_share::EndpointId = decode(required(data, "/local_endpoint_id")?)?;
            lines.push(message!(
                ctx,
                "Auto-approve output requests: {}",
                "自动允许输出请求：{}",
                display_value(ctx, required(data, "/auto_approve")?)
            ));
            if devices.is_empty() {
                lines.push(ctx.locale.text("No outputs.", "暂无音频输出。").into());
            }
            for device in devices {
                lines.push(super::super::audio_output::label(&device, viewer, ctx));
                lines.push(format!("  ID: {}", device.id));
                lines.push(message!(
                    ctx,
                    "  enabled: {} · delay: {} ms · auto-restore: {}",
                    "  启用：{} · 延迟：{} ms · 自动恢复共享：{}",
                    display_value(ctx, &json!(device.enabled)),
                    device.delay_ms,
                    display_value(ctx, &json!(device.allow_auto_restore))
                ));
                if device.candidate_online == Some(false) {
                    lines.push(ctx.locale.text("  owner offline", "  所属设备离线").into());
                }
            }
            page_footer(lines, data, command, ctx)?;
        }
        CliCommand::Output(
            OutputCommand::SetEnabled { .. } | OutputCommand::Rename { .. } | OutputCommand::SetDelay { .. },
        ) => {
            use lianyin_share::structs::invoke::{OutputConfigIssue, OutputConfigMutationOutcome};
            let outcome: OutputConfigMutationOutcome = decode(data)?;
            lines.push(ctx.locale.text("Saved.", "已保存。").into());
            for issue in outcome.issues {
                lines.push(match issue {
                    OutputConfigIssue::ZoneProjection { message } => message!(
                        ctx,
                        "Region list refresh failed: {message}",
                        "区域列表刷新未完成：{message}"
                    ),
                    OutputConfigIssue::DelayHandoff { zone_id, message } => message!(
                        ctx,
                        "Delay update for {zone_id} failed: {message}",
                        "区域 {zone_id} 的延迟更新未完成：{message}"
                    ),
                    OutputConfigIssue::Publication { message } => message!(
                        ctx,
                        "Device notification failed: {message}",
                        "设备通知未完成：{message}"
                    ),
                    OutputConfigIssue::PeerNotification { endpoint_id, message } => message!(
                        ctx,
                        "Notification to {endpoint_id} failed: {message}",
                        "通知设备 {endpoint_id} 未完成：{message}"
                    ),
                });
            }
        }
        CliCommand::Output(OutputCommand::SetAutoApprove { .. }) => {
            lines.push(message!(
                ctx,
                "Auto-approve output requests: {}",
                "自动允许输出请求：{}",
                display_value(ctx, required(data, "/auto_approve")?)
            ));
        }
        CliCommand::Output(OutputCommand::Pending(_)) => {
            let items = array(data, "/items")?;
            if items.is_empty() {
                lines.push(
                    ctx.locale
                        .text("No pending output requests.", "没有待处理的输出请求。")
                        .into(),
                );
            }
            for item in items {
                lines.push(format!(
                    "{} → {}",
                    string(item, "/requester_name")?,
                    string(item, "/device_name")?
                ));
                field(ctx, lines, ctx.locale.text("Request", "请求"), item, "/request_id");
                ctx.hint(
                    lines,
                    ctx.locale.text("Approve", "允许"),
                    [
                        "output",
                        "respond",
                        "--request-id",
                        string(item, "/request_id")?,
                        "--approve",
                        "true",
                    ],
                );
            }
            page_footer(lines, data, command, ctx)?;
        }
        CliCommand::Zone(ZoneCommand::SetMixing { .. }) => {
            mixing(lines, decode(required(data, "/mixing")?)?, ctx);
        }
        CliCommand::Zone(ZoneCommand::List(_)) => {
            let authority: ZoneControlAuthoritySnapshot = decode(required(data, "/authority")?)?;
            let active = authority.authority.target();
            let items = array(data, "/items")?;
            if items.is_empty() {
                lines.push(ctx.locale.text("No regions.", "暂无区域。").into());
            }
            for item in items {
                let id = string(item, "/id")?;
                let name = string(item, "/name")?;
                let target = item
                    .get("target")
                    .map(|value| decode::<lianyin_share::structs::zone_control::ZoneTarget>(value))
                    .transpose()?;
                let mark = if target.as_ref().is_some_and(|target| active == Some(target))
                    || (target.is_none() && authority.active_local_zone_id().map(String::as_str) == Some(id))
                {
                    "*"
                } else {
                    " "
                };
                let mode = if item["local"] == false {
                    ctx.locale.text("remote", "远端")
                } else {
                    item.pointer("/sync/transport_preference")
                        .and_then(Value::as_str)
                        .map(|preference| super::transport::label(ctx, preference))
                        .unwrap_or_else(|| ctx.locale.text("unavailable", "未就绪"))
                };
                let host = target
                    .as_ref()
                    .map(|target| target.host_endpoint_id.to_string())
                    .unwrap_or_default();
                let identity = if host.is_empty() {
                    id.to_owned()
                } else {
                    format!("{host} · {id}")
                };
                let source = item
                    .pointer("/sync/source_preference")
                    .and_then(Value::as_str)
                    .map(|value| format!(" · {}", super::transport::label(ctx, value)))
                    .unwrap_or_default();
                lines.push(format!("{mark} {name} · {mode}{source} ({identity})"));
                if item["local"] == false {
                    field(
                        ctx,
                        lines,
                        ctx.locale.text("Membership state", "成员状态"),
                        item,
                        "/status/state",
                    );
                    lines.push(
                        ctx.locale
                            .text("  Output details have not been queried.", "  尚未查询输出详情。")
                            .into(),
                    );
                    continue;
                }
                let outputs = array(item, "/devices")?
                    .iter()
                    .filter_map(Value::as_str)
                    .map(|id| ctx.output_names.get(id).map(String::as_str).unwrap_or(id))
                    .collect::<Vec<_>>()
                    .join(", ");
                lines.push(message!(ctx, "  outputs: {outputs}", "  输出：{outputs}"));
            }
            if active.is_some() {
                lines.push(ctx.locale.text("* current region", "* 当前区域").into());
            }
            page_footer(lines, data, command, ctx)?;
        }
        _ => {
            if let Some(status) = data["status"].as_str() {
                lines.push(
                    match status {
                        "pending" => ctx
                            .locale
                            .text("Waiting for the other device's approval.", "等待对端允许使用输出。"),
                        "granted" => ctx.locale.text("Output granted.", "已取得输出使用权。"),
                        "released" => ctx.locale.text("Output released.", "已释放输出。"),
                        "updated" => ctx.locale.text("Updated.", "已更新。"),
                        "created" => ctx.locale.text("Region created.", "已创建区域。"),
                        "deleted" => ctx.locale.text("Region deleted.", "已删除区域。"),
                        "selected" => ctx.locale.text("Current region selected.", "已选择当前区域。"),
                        "cancelled" => ctx.locale.text("Request cancelled.", "已取消请求。"),
                        "already_resolving" => ctx
                            .locale
                            .text("The request is already being resolved.", "对端已在处理请求。"),
                        "not_found" => ctx
                            .locale
                            .text("The request is no longer pending.", "请求已不在等待中。"),
                        other => other,
                    }
                    .into(),
                );
            }
            for (pointer, en, zh) in [
                ("/name", "Name", "名称"),
                ("/zone_id", "Region ID", "区域 ID"),
                ("/device_id", "Output ID", "输出 ID"),
                ("/approved", "Approved", "已允许"),
            ] {
                field(ctx, lines, ctx.locale.text(en, zh), data, pointer);
            }
            if let Some(issues) = data["issues"].as_array() {
                for issue in issues {
                    field(ctx, lines, ctx.locale.text("Incomplete", "未完成"), issue, "/message");
                }
            }
            if data["status"] == "pending" {
                field(ctx, lines, ctx.locale.text("Request", "请求"), data, "/request_id");
                ctx.hint(
                    lines,
                    ctx.locale.text("Cancel request", "取消请求"),
                    [
                        "output",
                        "cancel-claim",
                        "--endpoint-id",
                        string(data, "/endpoint_id")?,
                        "--request-id",
                        string(data, "/request_id")?,
                    ],
                );
            }
        }
    }
    Ok(())
}

pub(super) fn mixing(
    lines: &mut Vec<String>,
    settings: lianyin_share::structs::audio_input::ZoneMixingSettings,
    ctx: &Context,
) {
    lines.push(message!(
        ctx,
        "Background during overlays: {}%",
        "叠加时背景音量：{}%",
        settings.background_percent
    ));
    if let lianyin_share::structs::audio_input::ZoneLatencyLimit::Milliseconds(ms) = settings.latency_limit {
        lines.push(message!(ctx, "Latency limit: {ms} ms", "总延迟上限：{ms} 毫秒"));
    }
}
