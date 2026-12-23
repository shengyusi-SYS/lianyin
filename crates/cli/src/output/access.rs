use super::*;
use lianyin_share::structs::invoke::{
    PairingRecovery, PairingStatus, PendingCounterpartyDisplay, PendingRequestInfo, PendingRequestKind,
};
use lianyin_share::structs::permission::{DeviceRole, UserRelation};

pub(super) fn pending(lines: &mut Vec<String>, data: &Value, ctx: &Context) -> Result<()> {
    let request: PendingRequestInfo = decode(data)?;
    let id = request.request_id.to_string();
    let peer = request.endpoint_id.as_str();
    let name = match &request.counterparty_display {
        PendingCounterpartyDisplay::Resolved { display_name, .. } => display_name.as_str(),
        _ => peer,
    };
    lines.push(message!(ctx, "{name}  request {id}", "{name}  请求 {id}"));
    if let Some(message) = request.message {
        lines.push(message!(ctx, "Message: {message}", "说明：{message}"));
    }
    match request.kind {
        PendingRequestKind::AccessRequestIncoming {
            requested_role,
            requested_relation,
        } => {
            let role = role_name(requested_role);
            let relation = relation_name(requested_relation);
            lines.push(message!(
                ctx,
                "Requested access: {role}, {relation}",
                "申请访问：{role}，{relation}"
            ));
            ctx.hint(
                lines,
                ctx.locale.text("Approve", "批准"),
                [
                    "access",
                    "approve",
                    "--request-id",
                    &id,
                    "--role",
                    role,
                    "--relation",
                    relation,
                ],
            );
            ctx.hint(
                lines,
                ctx.locale.text("Reject", "拒绝"),
                ["access", "reject", "--request-id", &id],
            );
        }
        PendingRequestKind::AccessRequestOutgoing {
            requested_role,
            requested_relation,
        } => {
            lines.push(message!(
                ctx,
                "Waiting for approval: {}, {}",
                "等待批准：{}，{}",
                role_name(requested_role),
                relation_name(requested_relation)
            ));
        }
        PendingRequestKind::PairingInitiator {
            pairing_session_id,
            comparison,
        }
        | PendingRequestKind::PairingResponder {
            pairing_session_id,
            comparison,
        } => {
            if let Some(code) = &comparison.code {
                let code = pairing_code_for_display(code);
                lines.push(message!(
                    ctx,
                    "Compare both devices: {code}",
                    "请在两台设备上比对：{code}"
                ));
            }
            let (action, label) = match comparison.status {
                PairingStatus::Failed {
                    recovery: PairingRecovery::Retry,
                    ..
                } => ("continue", ctx.locale.text("Continue the same pairing", "继续本轮配对")),
                PairingStatus::CompareCodes if !comparison.locally_confirmed && comparison.code.is_some() => (
                    "confirm",
                    ctx.locale.text("Confirm if the codes match", "代码一致时确认"),
                ),
                PairingStatus::Finishing => {
                    lines.push(
                        ctx.locale
                            .text(
                                "Both devices confirmed. Finishing pairing…",
                                "两台设备均已确认，正在完成绑定…",
                            )
                            .into(),
                    );
                    ("status", ctx.locale.text("Check pairing", "查看配对状态"))
                }
                PairingStatus::WaitingForPeer => {
                    lines.push(
                        ctx.locale
                            .text("Waiting for the other device.", "等待另一设备确认。")
                            .into(),
                    );
                    (
                        "continue",
                        ctx.locale.text(
                            "If the other device already confirmed, continue this pairing",
                            "若对端已确认，可继续本轮配对",
                        ),
                    )
                }
                _ => {
                    lines.push(
                        ctx.locale
                            .text("Waiting for the comparison code.", "正在等待比对代码。")
                            .into(),
                    );
                    ("status", ctx.locale.text("Check pairing", "查看配对状态"))
                }
            };
            ctx.hint(
                lines,
                label,
                [
                    "pair",
                    action,
                    "--endpoint-id",
                    peer,
                    "--request-id",
                    &id,
                    "--session-id",
                    &pairing_session_id.to_string(),
                ],
            );
        }
    }
    Ok(())
}

fn role_name(role: DeviceRole) -> &'static str {
    match role {
        DeviceRole::Full => "full",
        DeviceRole::Library => "library",
        DeviceRole::Player => "player",
    }
}

fn relation_name(relation: UserRelation) -> &'static str {
    match relation {
        UserRelation::Family => "family",
        UserRelation::Friend => "friend",
        UserRelation::Guest => "guest",
        UserRelation::Custom => "custom",
    }
}
