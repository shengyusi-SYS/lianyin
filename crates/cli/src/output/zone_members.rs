//! Human formatting only; membership decisions and progress come from Invoke.
use super::*;
use lianyin_local_ipc::contract::OutputCommand;
use lianyin_share::structs::permission::Permissions;
use lianyin_share::structs::zone_control::{
    DeviceZoneUsage, ZoneJoinRequest, ZoneJoinStatus, ZoneMemberDetails, ZonePeerPolicy, ZoneTarget,
};

pub(super) fn render(lines: &mut Vec<String>, data: &Value, command: &CliCommand, ctx: &Context) -> Result<bool> {
    match command {
        CliCommand::Zone(ZoneCommand::Directory { .. } | ZoneCommand::Joined(_) | ZoneCommand::Pending(_)) => {
            for item in array(data, "/items")? {
                if item.get("request_id").is_some() {
                    join(lines, item, ctx)?;
                } else {
                    target(lines, item, ctx)?;
                    field(ctx, lines, ctx.locale.text("Name", "名称"), item, "/name");
                    field(
                        ctx,
                        lines,
                        ctx.locale.text("Membership", "成员身份"),
                        item,
                        "/membership_id",
                    );
                    field(ctx, lines, ctx.locale.text("State", "状态"), item, "/status/state");
                }
            }
            if array(data, "/items")?.is_empty() {
                lines.push(ctx.locale.text("No entries.", "暂无记录。").into());
            }
            page_footer(lines, data, command, ctx)?;
        }
        CliCommand::Zone(ZoneCommand::Details { .. }) => {
            let details: ZoneMemberDetails = decode(data)?;
            target(lines, data, ctx)?;
            lines.push(details.info.name);
            if details.info.devices.is_empty() {
                lines.push(ctx.locale.text("No outputs.", "暂无音频输出。").into());
            } else {
                lines.push(format!("{}:", ctx.locale.text("Outputs", "音频输出")));
                for device in &details.info.devices {
                    let name = details
                        .output_device_names
                        .get(device)
                        .or_else(|| details.info.output_device_names.get(device))
                        .map(String::as_str)
                        .unwrap_or(device);
                    let mut line = format!("  {name}");
                    if let Some(level) = details.output_levels.get(device) {
                        line.push_str(&format!(" {level}%"));
                    }
                    if let Some(wiring) = details.output_channels.get(device) {
                        if wiring.is_empty() {
                            line.push_str(ctx.locale.text(" · Silent", " · 静音"));
                        }
                        for (port, sources) in wiring {
                            let labels = sources
                                .iter()
                                .map(|source| source.code())
                                .collect::<Vec<_>>()
                                .join(" + ");
                            line.push_str(&format!(" · {port} ← {labels}"));
                        }
                    }
                    if ctx.details && name != device {
                        line.push_str(&format!(" ({device})"));
                    }
                    lines.push(line);
                }
            }
            let members: Vec<_> = details
                .members
                .iter()
                .map(|member| {
                    let endpoint = member.endpoint_id.to_string();
                    let name = ctx
                        .member_names
                        .get(&endpoint)
                        .cloned()
                        .unwrap_or_else(|| endpoint.clone());
                    (endpoint, name)
                })
                .collect();
            let labels = crate::terminal::distinct_labels(&members, false);
            for ((member, (endpoint, name)), label) in details.members.into_iter().zip(members).zip(labels) {
                let capabilities = permission_names(member.capabilities.permissions(), ctx);
                if ctx.details {
                    let identity = if name == endpoint || label != name {
                        label
                    } else {
                        format!("{name} ({endpoint})")
                    };
                    lines.push(format!("{} · {} · {}", identity, member.membership_id, capabilities));
                } else {
                    lines.push(format!("{label} · {capabilities}"));
                }
            }
            for request in array(data, "/joins")? {
                join(lines, request, ctx)?;
            }
        }
        CliCommand::Zone(
            ZoneCommand::Invite { .. }
            | ZoneCommand::Join { .. }
            | ZoneCommand::JoinStatus { .. }
            | ZoneCommand::RespondJoin { .. }
            | ZoneCommand::CancelJoin { .. },
        ) => join(lines, data, ctx)?,
        CliCommand::Zone(
            ZoneCommand::Capabilities { .. } | ZoneCommand::RemoveMember { .. } | ZoneCommand::Leave { .. },
        ) => {
            target(lines, data, ctx)?;
            field(
                ctx,
                lines,
                ctx.locale.text("Membership", "成员身份"),
                data,
                "/membership_id",
            );
            field(
                ctx,
                lines,
                ctx.locale.text("Capabilities", "动作权限"),
                data,
                "/capabilities",
            );
            lines.push(
                match data["status"].as_str() {
                    Some("member_removed") => ctx.locale.text("Member removed from Zone.", "已从区域移除成员。"),
                    Some("left") => ctx.locale.text("Left Zone.", "已退出区域。"),
                    _ => ctx.locale.text("Updated.", "已更新。"),
                }
                .into(),
            );
        }
        CliCommand::Zone(ZoneCommand::PeerPolicy { .. } | ZoneCommand::SetPeerPolicy { .. }) => {
            field(
                ctx,
                lines,
                ctx.locale.text("Accept invitations", "自动接受邀请"),
                data,
                "/auto_accept",
            );
            field(
                ctx,
                lines,
                ctx.locale.text("Approve applications", "自动批准申请"),
                data,
                "/auto_approve",
            );
            if data["auto_approve"] == true {
                lines.push(format!(
                    "{}: {}",
                    ctx.locale.text("Initial permissions", "初始权限"),
                    permission_names(decode::<ZonePeerPolicy>(data)?.initial_capabilities.permissions(), ctx)
                ));
            }
        }
        CliCommand::Output(OutputCommand::Usage { .. }) => {
            let usage: DeviceZoneUsage = decode(data)?;
            for zone in usage.zones {
                lines.push(format!(
                    "{} · {} · {}",
                    zone.name, zone.target.host_endpoint_id, zone.target.zone_id
                ));
            }
            if usage.unavailable {
                lines.push(
                    ctx.locale
                        .text(
                            "Some Zone usage could not be read; this list is incomplete.",
                            "部分区域使用情况暂不可读，此列表不完整。",
                        )
                        .into(),
                );
            } else if array(data, "/zones")?.is_empty() {
                lines.push(ctx.locale.text("No Zone usage found.", "未发现区域使用关系。").into());
            }
        }
        CliCommand::Output(OutputCommand::JoinPolicy { .. } | OutputCommand::SetJoinPolicy { .. }) => {
            field(
                ctx,
                lines,
                ctx.locale.text("Require Zone membership", "要求加入区域"),
                data,
                "/require_zone_membership",
            );
            field(
                ctx,
                lines,
                ctx.locale.text("Allow provider to join Zone", "允许提供方加入区域"),
                data,
                "/allow_provider_join_zone",
            );
        }
        CliCommand::Zone(ZoneCommand::AddOutput { .. }) if data["status"] == "provider_view_consent_required" => {
            lines.push(ctx.locale.text(
                "This output requires its provider to join this region. Add --allow-provider-view to allow it to join and view the region.",
                "此音响要求提供方加入该区域。如同意其查看区域，请在原命令后加 --allow-provider-view。",
            ).into());
        }
        CliCommand::Zone(ZoneCommand::AddOutput { .. }) if data.get("request").is_some() => {
            lines.push(
                if data["status"] == "pending_approval" {
                    ctx.locale
                        .text("Waiting for Zone membership approval.", "等待区域成员审批。")
                } else if data["status"] == "preparing_output" {
                    ctx.locale.text("Preparing output.", "正在准备输出。")
                } else {
                    ctx.locale.text(
                        "Membership joined; output is unavailable.",
                        "已加入成员，但输出暂不可用。",
                    )
                }
                .into(),
            );
            join(lines, required(data, "/request")?, ctx)?;
        }
        _ => return Ok(false),
    }
    Ok(true)
}

fn target(lines: &mut Vec<String>, data: &Value, ctx: &Context) -> Result<()> {
    let target: ZoneTarget = decode(required(data, "/target")?)?;
    lines.push(format!(
        "{}: {} · {}",
        ctx.locale.text("Zone", "区域"),
        target.host_endpoint_id,
        target.zone_id
    ));
    Ok(())
}

fn join(lines: &mut Vec<String>, data: &Value, ctx: &Context) -> Result<()> {
    let request: ZoneJoinRequest = decode(data)?;
    target(lines, data, ctx)?;
    lines.push(format!("{} · {}", request.zone_name, request.request_id));
    lines.push(
        match request.status {
            ZoneJoinStatus::AwaitingConsent if data["needs_decision"] == true && request.invitation => {
                ctx.locale.text("Invitation awaiting my decision", "邀请待我确认")
            }
            ZoneJoinStatus::AwaitingConsent if data["needs_decision"] == true => {
                ctx.locale.text("Awaiting my decision", "待我确认")
            }
            ZoneJoinStatus::AwaitingConsent if request.invitation => {
                ctx.locale.text("Awaiting invitee", "等待对方接受邀请")
            }
            ZoneJoinStatus::AwaitingConsent => ctx.locale.text("Awaiting host", "等待区域所在设备确认"),
            ZoneJoinStatus::Preparing if data["retry_decision"] == true => ctx
                .locale
                .text("Awaiting receipt. Retry acceptance.", "等待回执，可重试发送同意决定"),
            ZoneJoinStatus::Preparing if data["retry_decision"] == false => ctx
                .locale
                .text("Awaiting receipt. Retry decline.", "等待回执，可重试发送拒绝决定"),
            ZoneJoinStatus::Preparing => ctx.locale.text("Preparing", "准备中"),
            ZoneJoinStatus::Committed
                if request.output_result
                    == Some(lianyin_share::structs::zone_control::ZoneJoinOutputResult::Unavailable) =>
            {
                ctx.locale.text("Joined, output unavailable", "已加入，输出暂不可用")
            }
            ZoneJoinStatus::Committed if request.output.is_some() && request.output_result.is_none() => {
                ctx.locale.text("Joined, preparing output", "已加入，正在准备输出")
            }
            ZoneJoinStatus::Committed => ctx.locale.text("Joined Zone", "已加入区域"),
            ZoneJoinStatus::Aborted { .. } => ctx.locale.text("Request ended", "请求已结束"),
        }
        .into(),
    );
    lines.push(format!(
        "{}: {}",
        ctx.locale.text("Client", "客户端"),
        request.client_endpoint_id
    ));
    if request.output.is_none() && request.host_consented {
        lines.push(format!(
            "{}: {}",
            ctx.locale.text("Initial permissions", "初始权限"),
            permission_names(request.initial_capabilities.permissions(), ctx)
        ));
    }
    if let ZoneJoinStatus::Aborted { reason } = request.status {
        lines.push(format!("{reason:?}"));
    }
    if let Some(outcome) = request.output_result {
        lines.push(format!("{}: {outcome:?}", ctx.locale.text("Output result", "输出结果")));
    }
    ctx.hint(
        lines,
        ctx.locale.text("Check request", "查询请求"),
        [
            "zone",
            "join-status",
            &request.target.zone_id,
            "--host",
            &request.target.host_endpoint_id.to_string(),
            "--request-id",
            &request.request_id.to_string(),
        ],
    );
    Ok(())
}

fn permission_names(permissions: Permissions, ctx: &Context) -> String {
    let actions = [
        (Permissions::ZONE_TRANSPORT, "playback", "播放"),
        (Permissions::ZONE_VOLUME, "volume", "音量"),
        (Permissions::ZONE_SEEK, "seek", "进度"),
        (Permissions::ZONE_OVERLAY, "overlay audio", "插播音频"),
        (Permissions::ZONE_QUEUE_EDIT, "edit queue", "编辑队列"),
    ]
    .into_iter()
    .filter(|(permission, _, _)| permissions.contains(*permission))
    .map(|(_, en, zh)| ctx.locale.text(en, zh))
    .collect::<Vec<_>>();
    if actions.is_empty() {
        ctx.locale.text("read only", "只读").to_string()
    } else {
        actions.join(", ")
    }
}
