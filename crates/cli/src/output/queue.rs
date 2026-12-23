use super::*;
use lianyin_local_ipc::contract::QueueCommand;
use lianyin_share::structs::invoke::{QueueMutationIssue, QueueMutationIssueKind};

pub(super) fn render(lines: &mut Vec<String>, data: &Value, command: &QueueCommand, ctx: &Context) -> Result<()> {
    match command {
        QueueCommand::List { .. } => {
            if ctx.details {
                field(ctx, lines, ctx.locale.text("Region", "区域"), data, "/zone_id");
            }
            let items = array(data, "/items")?;
            if items.is_empty() {
                lines.push(ctx.locale.text("No queues.", "暂无队列。").into());
            }
            let labels = items
                .iter()
                .map(|item| Ok((string(item, "/id")?.to_owned(), string(item, "/name")?.to_owned())))
                .collect::<Result<Vec<_>>>()?;
            let labels = super::super::terminal::distinct_labels(&labels, ctx.details);
            for (item, label) in items.iter().zip(labels) {
                let id = string(item, "/id")?;
                let mark = if data["current_queue_id"] == id { "*" } else { " " };
                lines.push(format!("{mark} {label}"));
            }

            page_footer(lines, data, &CliCommand::Queue(command.clone()), ctx)?;
        }
        QueueCommand::Tracks { .. } => {
            if ctx.details {
                field(ctx, lines, ctx.locale.text("Queue", "队列"), data, "/queue_id");
            }
            tracks(lines, data, ctx)?;
            page_footer(lines, data, &CliCommand::Queue(command.clone()), ctx)?;
        }
        QueueCommand::ClearOthers { .. } => {
            let deleted = array(data, "/receipt/result/Ok/deleted_queue_ids")?;
            lines.push(message!(ctx, "Deleted {} queues.", "已删除 {} 个队列。", deleted.len()));
            if ctx.details {
                for id in deleted {
                    lines.push(message!(ctx, "Deleted queue: {}", "已删除队列：{}", text(id)));
                }
            }
            issues(lines, data, ctx)?;
        }
        _ => {
            let (en, zh) = match command {
                QueueCommand::Select { .. } => ("Queue selected.", "已选择队列。"),
                QueueCommand::Add { .. } => ("Track added.", "已添加曲目。"),
                QueueCommand::Remove { .. } => ("Entry removed.", "已移除条目。"),
                QueueCommand::Move { .. } => ("Entry moved.", "已移动条目。"),
                QueueCommand::Rename { .. } => ("Queue renamed.", "已重命名队列。"),
                QueueCommand::Delete { .. } => ("Queue deleted.", "已删除队列。"),
                QueueCommand::Reorder { .. } => ("Queue moved.", "已移动队列。"),
                QueueCommand::Copy { .. } => ("Queue copied.", "已复制队列。"),
                QueueCommand::Save { .. } => ("Collection saved.", "已保存歌单。"),
                _ => unreachable!(),
            };
            lines.push(ctx.locale.text(en, zh).into());
            if matches!(command, QueueCommand::Remove { .. })
                && data.pointer("/receipt/result/Ok/version").is_some_and(Value::is_null)
            {
                lines.push(ctx.locale.text("Empty queue removed.", "空队列已移除。").into());
            }
            for (pointer, en, zh) in [
                ("/zone_id", "Region", "区域"),
                ("/queue_id", "Queue", "队列"),
                ("/entry_id", "Entry", "条目"),
                ("/moved_entry_id", "Entry", "条目"),
                ("/receipt/result/Ok/created_queue/queue/id", "New queue", "新队列"),
                ("/musiclist/id", "Collection", "歌单"),
                ("/receipt/target/host_endpoint_id", "Host", "承载端"),
                ("/receipt/target/zone_id", "Region", "区域"),
                ("/receipt/queue/target/host_endpoint_id", "Host", "承载端"),
                ("/receipt/queue/target/zone_id", "Region", "区域"),
                ("/receipt/queue/queue_id", "Queue", "队列"),
            ] {
                if ctx.details {
                    field(ctx, lines, ctx.locale.text(en, zh), data, pointer);
                }
            }
            issues(lines, data, ctx)?;
        }
    }
    Ok(())
}

pub(super) fn tracks(lines: &mut Vec<String>, data: &Value, ctx: &Context) -> Result<()> {
    let items = array(data, "/items")?;
    if items.is_empty() {
        lines.push(ctx.locale.text("No tracks.", "暂无曲目。").into());
    }
    for item in items {
        let title = string(item, "/music/title")?;
        let artist = item.pointer("/music/artist").and_then(Value::as_str).unwrap_or("");
        lines.push(if artist.is_empty() {
            title.to_owned()
        } else {
            format!("{title} · {artist}")
        });
        if ctx.details {
            lines.push(message!(
                ctx,
                "  entry: {} · music: {}",
                "  条目：{} · 歌曲：{}",
                string(item, "/entry_id")?,
                string(item, "/music_id")?
            ));
        }
    }
    Ok(())
}

fn issues(lines: &mut Vec<String>, data: &Value, ctx: &Context) -> Result<()> {
    if let Some(value) = data.get("issues") {
        let issues: Vec<QueueMutationIssue> = decode(value)?;
        for issue in issues {
            let phase = match issue.kind {
                QueueMutationIssueKind::PlaybackHandoff => ctx.locale.text("Playback handoff", "播放衔接"),
                QueueMutationIssueKind::WorkspacePersistence => ctx.locale.text("Workspace save", "工作区保存"),
                QueueMutationIssueKind::ProjectionRefresh => ctx.locale.text("Display refresh", "显示刷新"),
            };
            let zone = issue.zone_id.map(|id| format!(" ({id})")).unwrap_or_default();
            lines.push(message!(
                ctx,
                "Incomplete: {phase}{zone} · {}",
                "未完成：{phase}{zone} · {}",
                issue.reason
            ));
        }
    }
    if let Some(zones) = data
        .get("superseded_zones")
        .and_then(Value::as_array)
        .filter(|zones| !zones.is_empty())
    {
        lines.push(message!(
            ctx,
            "Playback replaced by a later request: {}",
            "播放已由后续操作接管：{}",
            text(&json!(zones))
        ));
    }
    Ok(())
}
