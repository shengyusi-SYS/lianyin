use super::*;
use lianyin_local_ipc::contract::CommercialCommand;
use lianyin_share::structs::commercial_authorization::{
    AssistedActivationPhase, AssistedActivationView, CommercialAccessView, CommercialAuthorizationView,
    CommercialPrimaryAction, CommercialSessionView,
};

pub(super) fn render(lines: &mut Vec<String>, data: &Value, command: &CommercialCommand, ctx: &Context) -> Result<()> {
    match command {
        CommercialCommand::LoginStart if data.get("user_code").is_some() => {
            let start: lianyin_share::structs::commercial_authorization::CommercialDeviceLoginStart = decode(data)?;
            lines.extend(crate::commercial_login_instructions(&start, ctx));
            ctx.hint(
                lines,
                ctx.locale.text("Wait for sign-in", "等待登录"),
                ["account", "login", "wait", "--attempt-id", &start.attempt_id],
            );
        }
        CommercialCommand::LoginPoll { .. } if data.get("session").is_some() => {
            return render(lines, data, &CommercialCommand::Status, ctx);
        }
        CommercialCommand::PageUrl { .. } => lines.push(string(data, "/url")?.to_owned()),
        CommercialCommand::ActivationStart { endpoint_id } => {
            let id = string(data, "/operation_id")?;
            lines.push(message!(
                ctx,
                "Activation requested from: {endpoint_id}",
                "已向此设备请求代激活：{endpoint_id}"
            ));
            lines.push(message!(ctx, "Request: {id}", "请求：{id}"));
            ctx.hint(
                lines,
                ctx.locale.text("Wait for installation", "等待激活完成"),
                ["account", "activation", "wait", "--operation-id", id],
            );
            ctx.hint(
                lines,
                ctx.locale.text("Cancel request", "取消请求"),
                ["account", "activation", "cancel", "--operation-id", id],
            );
        }
        CommercialCommand::ActivationStatus | CommercialCommand::ActivationCancel { .. } => {
            let view: AssistedActivationView = decode(data)?;
            if let Some(operation) = view.outgoing {
                let id = operation.operation_id.to_string();
                lines.push(message!(ctx, "Request: {id}", "请求：{id}"));
                lines.push(message!(
                    ctx,
                    "Helper: {} ({})",
                    "协助设备：{} ({})",
                    operation.display_name,
                    operation.endpoint_id
                ));
                lines.push(message!(
                    ctx,
                    "Activation: {}",
                    "激活状态：{}",
                    crate::locale::activation_phase(ctx.locale, operation.phase)
                ));
                if let Some(failure) = operation.failure {
                    lines.push(message!(ctx, "Reason: {failure}", "原因：{failure}"));
                }
                match operation.phase {
                    AssistedActivationPhase::Installed => {
                        lines.push(
                            ctx.locale
                                .text("Activation installed on this device.", "此设备已激活。")
                                .into(),
                        );
                        ctx.hint(lines, ctx.locale.text("Devices", "设备列表"), ["node", "list"]);
                    }
                    AssistedActivationPhase::Failed => {
                        ctx.hint(
                            lines,
                            ctx.locale.text("Account status", "账号状态"),
                            ["account", "status"],
                        );
                    }
                    _ => {
                        ctx.hint(
                            lines,
                            ctx.locale.text("Wait for installation", "等待激活完成"),
                            ["account", "activation", "wait", "--operation-id", &id],
                        );
                        ctx.hint(
                            lines,
                            ctx.locale.text("Cancel request", "取消请求"),
                            ["account", "activation", "cancel", "--operation-id", &id],
                        );
                    }
                }
            } else {
                lines.push(ctx.locale.text("No activation request.", "暂无代激活请求。").into());
                ctx.hint(
                    lines,
                    ctx.locale.text("Find a helper", "查找协助设备"),
                    ["node", "discover"],
                );
            }
        }
        CommercialCommand::Status
        | CommercialCommand::Verify
        | CommercialCommand::ActivateDevice
        | CommercialCommand::StartTrial
        | CommercialCommand::Logout
        | CommercialCommand::LoginStart => {
            let view: CommercialAuthorizationView = decode(data)?;
            lines.push(message!(
                ctx,
                "Account: {}",
                "账号：{}",
                match view.session {
                    CommercialSessionView::SignedIn => ctx.locale.text("signed in", "已登录"),
                    CommercialSessionView::SignedOut => ctx.locale.text("signed out", "未登录"),
                }
            ));
            lines.push(message!(
                ctx,
                "This device: {}",
                "此设备：{}",
                if view.current_device_enabled {
                    ctx.locale.text("enabled", "已启用")
                } else {
                    ctx.locale.text("not enabled", "未启用")
                }
            ));
            lines.push(message!(
                ctx,
                "Cross-device access: {}",
                "跨设备访问：{}",
                match view.access {
                    CommercialAccessView::LocalOnly => ctx.locale.text("local only", "仅本机"),
                    CommercialAccessView::AvailableToEnable => ctx.locale.text("ready to enable", "可以启用"),
                    CommercialAccessView::Active => ctx.locale.text("active", "已激活"),
                }
            ));
            if let Some(quota) = view.device_quota {
                lines.push(message!(
                    ctx,
                    "Device slots: {} / {}",
                    "设备名额：{} / {}",
                    quota.active,
                    quota.limit
                ));
                if view.access == CommercialAccessView::AvailableToEnable && quota.active >= quota.limit {
                    ctx.hint(
                        lines,
                        ctx.locale.text("Manage device slots", "管理设备名额"),
                        ["account", "link", "devices"],
                    );
                }
            }
            match view.primary_action {
                CommercialPrimaryAction::SignIn => {
                    ctx.hint(lines, ctx.locale.text("Sign in", "登录"), ["account", "login"]);
                    if !view.current_device_enabled {
                        ctx.hint(
                            lines,
                            ctx.locale
                                .text("Or find a device to help activate", "或寻找设备帮助激活"),
                            ["node", "discover"],
                        );
                    }
                }
                CommercialPrimaryAction::StartTrial => ctx.hint(
                    lines,
                    ctx.locale.text("Start trial", "开始试用"),
                    ["account", "start-trial"],
                ),
                CommercialPrimaryAction::OpenEntitlements => ctx.hint(
                    lines,
                    ctx.locale.text("Manage entitlements", "管理权益"),
                    ["account", "link", "entitlements"],
                ),
                CommercialPrimaryAction::OpenAccountCenter => ctx.hint(
                    lines,
                    ctx.locale.text("Manage account", "管理账号"),
                    ["account", "link", "account"],
                ),
                CommercialPrimaryAction::EnableCurrent => ctx.hint(
                    lines,
                    ctx.locale.text("Enable this device", "激活此设备"),
                    ["account", "activate"],
                ),
                CommercialPrimaryAction::None => {}
            }
        }
        CommercialCommand::LoginPoll { .. } | CommercialCommand::LoginCancel { .. } => record(ctx, lines, data),
    }
    Ok(())
}
