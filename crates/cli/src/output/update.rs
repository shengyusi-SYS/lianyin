use super::*;
use lianyin_local_ipc::contract::{CatalogUpdateSummary, UpdateCommand};
use lianyin_share::structs::catalog_metadata::{CatalogMetadataDifference, CatalogUpdateFailure, CatalogUpdatePhase};

pub(super) fn render(lines: &mut Vec<String>, data: &Value, command: &UpdateCommand, ctx: &Context) -> Result<()> {
    if data.is_null() {
        lines.push(ctx.locale.text("No recent update.", "暂无近期更新。").into());
        match command {
            UpdateCommand::Status { target } | UpdateCommand::Diff { target, .. } => {
                let [flag, id] = target_words(target)?;
                ctx.hint(
                    lines,
                    ctx.locale.text("Start update", "开始更新"),
                    ["update", "start", flag, id],
                );
            }
            _ => lines.push(
                ctx.locale
                    .text(
                        "Query update status using the original local target.",
                        "请使用原本地目标查询更新状态。",
                    )
                    .into(),
            ),
        }
        return Ok(());
    }
    let view: CatalogUpdateSummary = decode(data)?;
    summary(lines, &view, ctx);
    if matches!(command, UpdateCommand::Diff { .. }) {
        differences(lines, data, ctx)?;
        page_footer(lines, data, &CliCommand::Update(command.clone()), ctx)?;
    }
    Ok(())
}

pub(super) fn differences(lines: &mut Vec<String>, data: &Value, ctx: &Context) -> Result<()> {
    let differences: Vec<CatalogMetadataDifference> = decode(required(data, "/differences")?)?;
    for difference in differences {
        lines.push(message!(
            ctx,
            "Track: {} ({})",
            "曲目：{}（{}）",
            difference.current.meta.title,
            difference.music_id
        ));
        for group in difference.groups {
            let protection = if group.protected {
                ctx.locale.text(" (protected; retained)", "（人工修改，已保留）")
            } else {
                ""
            };
            lines.push(format!("  {}{protection}", group.group.key()));
            lines.push(message!(
                ctx,
                "    Current: {}",
                "    当前：{}",
                difference.current.group_value(group.group)?
            ));
            lines.push(message!(
                ctx,
                "    Source: {}",
                "    来源：{}",
                difference.incoming.group_value(group.group)?
            ));
            if difference.known_empty_groups.contains(&group.group) {
                lines.push(
                    ctx.locale
                        .text("    Source explicitly clears this group.", "    来源明确清空此组资料。")
                        .into(),
                );
            }
        }
    }
    Ok(())
}

pub(super) fn summary(lines: &mut Vec<String>, view: &CatalogUpdateSummary, ctx: &Context) {
    let partial = view.is_partial();
    let state = match view.phase {
        CatalogUpdatePhase::Fetching => ctx.locale.text("Update running", "正在更新"),
        CatalogUpdatePhase::Reviewing => ctx.locale.text("Awaiting a decision", "等待决定"),
        CatalogUpdatePhase::Finished if partial => {
            ctx.locale.text("Finished with partial results", "已完成，结果不完整")
        }
        CatalogUpdatePhase::Finished => ctx.locale.text("Finished", "已完成"),
        CatalogUpdatePhase::Aborted if view.failure == Some(CatalogUpdateFailure::Cancelled) => {
            ctx.locale.text("Stopped", "已停止")
        }
        CatalogUpdatePhase::Aborted => ctx.locale.text("Update aborted", "更新已中止"),
    };
    lines.push(format!("{state}: {}", view.display_name));
    let target_flags = target_words(&view.target).ok();
    let id = match &view.target {
        lianyin_share::structs::catalog_metadata::CatalogUpdateTarget::ZoneExact { target, .. } => {
            target.zone_id.as_str()
        }
        _ => target_flags.map(|words| words[1]).unwrap_or_default(),
    };
    lines.push(message!(ctx, "Target: {id}", "目标：{id}"));
    lines.push(message!(
        ctx,
        "Tracks read: {}  Fields updated: {}  Kept: {}  Manual fields kept: {}  Failed: {}",
        "已读取曲目：{}  已更新字段：{}  已保留：{}  已保留人工字段：{}  失败：{}",
        view.counts.obtained,
        view.counts.accepted_groups,
        view.counts.kept_groups,
        view.counts.protected_groups,
        view.counts.failed
    ));
    if let Some(failure) = view.failure {
        let reason = match failure {
            CatalogUpdateFailure::SourceUnavailable => ctx.locale.text("Source unavailable", "来源不可用"),
            CatalogUpdateFailure::SourceChanged => ctx
                .locale
                .text("Source changed; start a fresh update", "来源已改变，请重新发起更新"),
            CatalogUpdateFailure::FetchFailed => ctx.locale.text("Could not read source data", "未能读取来源资料"),
            CatalogUpdateFailure::PublishFailed => ctx.locale.text("Could not save the update", "未能保存更新"),
            CatalogUpdateFailure::Cancelled => ctx.locale.text("Stopped by request", "已按请求停止"),
        };
        lines.push(message!(ctx, "Reason: {reason}", "原因：{reason}"));
    }
    for scope in &view.failed_scopes {
        lines.push(message!(
            ctx,
            "Failed: {} ({})",
            "失败：{} ({})",
            scope.display_name,
            scope.count
        ));
    }
    match view.phase {
        CatalogUpdatePhase::Fetching => {
            if let Some([flag, id]) = target_flags {
                ctx.hint(
                    lines,
                    ctx.locale.text("Wait", "等待完成"),
                    ["update", "wait", flag, id, "--operation-id", &view.operation_id],
                );
            }
            ctx.hint(
                lines,
                ctx.locale.text("Stop", "停止"),
                ["update", "stop", "--operation-id", &view.operation_id],
            );
        }
        CatalogUpdatePhase::Reviewing => {
            lines.push(message!(ctx, "Differences: {}", "差异：{}", view.differences_count));
            if let Some([flag, id]) = target_flags {
                ctx.hint(
                    lines,
                    ctx.locale.text("Review", "查看差异"),
                    ["update", "diff", flag, id],
                );
            }
            let revision = view.revision.to_string();
            for (label, choice) in [
                (ctx.locale.text("Adopt remaining", "采用剩余来源资料"), "accept-source"),
                (ctx.locale.text("Keep remaining", "保留剩余本地资料"), "keep-local"),
            ] {
                ctx.hint(
                    lines,
                    label,
                    [
                        "update",
                        "decide",
                        "--operation-id",
                        &view.operation_id,
                        "--revision",
                        &revision,
                        "--choice",
                        choice,
                    ],
                );
            }
        }
        CatalogUpdatePhase::Finished if partial => {
            ctx.hint(
                lines,
                ctx.locale.text("Retry failed work", "重试失败项"),
                ["update", "retry", "--operation-id", &view.operation_id],
            );
        }
        CatalogUpdatePhase::Aborted => {
            lines.push(
                ctx.locale
                    .text("Saved changes are retained.", "已保存的变更保留。")
                    .into(),
            );
            if let Some([flag, id]) = target_flags {
                ctx.hint(
                    lines,
                    ctx.locale.text("Start update", "开始更新"),
                    ["update", "start", flag, id],
                );
            }
        }
        CatalogUpdatePhase::Finished => {}
    }
}
