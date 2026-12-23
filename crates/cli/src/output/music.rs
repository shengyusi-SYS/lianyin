use super::*;
use lianyin_local_ipc::contract::{MusicCommand, PlaylistCommand};

pub(super) fn collections(lines: &mut Vec<String>, data: &Value, ctx: &Context) -> Result<()> {
    let items = array(data, "/items")?;
    if items.is_empty() {
        lines.push(ctx.locale.text("No collections.", "暂无歌单。").into());
    }
    for item in items {
        lines.push(format!(
            "{} ({})",
            string(item, "/music_list/name")?,
            string(item, "/music_list/id")?
        ));
    }
    Ok(())
}

fn translations(line: &Value) -> impl Iterator<Item = &Value> {
    line["variants"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|v| v["role"] == "translation")
}

pub(super) fn music(lines: &mut Vec<String>, data: &Value, command: &MusicCommand, ctx: &Context) -> Result<()> {
    match command {
        MusicCommand::Detail { .. } => {
            field(ctx, lines, ctx.locale.text("Title", "曲名"), data, "/meta/title");
            field(ctx, lines, ctx.locale.text("Artist", "艺术家"), data, "/meta/artist");
            field(ctx, lines, ctx.locale.text("Album", "专辑"), data, "/meta/album");
            field(ctx, lines, ctx.locale.text("Format", "格式"), data, "/detail/format");
            field(
                ctx,
                lines,
                ctx.locale.text("Duration (ms)", "时长（毫秒）"),
                data,
                "/meta/duration_ms",
            );
            for file in array(data, "/resources")? {
                field(ctx, lines, ctx.locale.text("File", "文件"), file, "/local_path");
            }
            if ctx.details {
                field(
                    ctx,
                    lines,
                    ctx.locale.text("Sample rate (Hz)", "采样率（Hz）"),
                    data,
                    "/detail/sample_rate",
                );
                field(ctx, lines, ctx.locale.text("Music ID", "曲目 ID"), data, "/music_id");
            }
        }
        MusicCommand::Lyrics { .. } => {
            let items = array(data, "/lines")?;
            if items.is_empty() {
                lines.push(ctx.locale.text("No lyrics.", "暂无歌词。").into());
            }
            let languages: Vec<_> = data["translation_languages"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            let selected = lianyin_share::structs::lyrics::automatic_translation(&languages, ctx.locale.code());
            for line in items {
                let text = string(line, "/text")?;
                lines.push(match line.get("start_ms").and_then(Value::as_u64) {
                    Some(ms) => format!(
                        "[{:02}:{:02}.{:02}] {text}",
                        ms / 60000,
                        (ms / 1000) % 60,
                        (ms % 1000) / 10
                    ),
                    None => text.into(),
                });
                if let Some(translation) = line.get("translation").and_then(Value::as_str) {
                    lines.push(translation.to_owned());
                }
                if let Some(selected) = selected {
                    lines.extend(
                        translations(line)
                            .filter(|v| {
                                v["language"]
                                    .as_str()
                                    .is_some_and(|tag| tag.eq_ignore_ascii_case(selected))
                            })
                            .filter_map(|v| v["text"].as_str().map(str::to_owned)),
                    );
                }
            }
            page_footer(lines, data, &CliCommand::Music(command.clone()), ctx)?;
        }
        MusicCommand::Liked { .. } | MusicCommand::SetLiked { .. } => {
            field(ctx, lines, ctx.locale.text("Liked", "已喜欢"), data, "/is_liked");
        }
    }
    Ok(())
}

pub(super) fn playlist(lines: &mut Vec<String>, data: &Value, command: &PlaylistCommand, ctx: &Context) -> Result<()> {
    match command {
        PlaylistCommand::Remote { .. } => {
            collections(lines, data, ctx)?;
            page_footer(lines, data, &CliCommand::Playlist(command.clone()), ctx)?;
        }
        PlaylistCommand::Details { .. } => {
            let list = required(data, "/musiclist")?;
            field(ctx, lines, ctx.locale.text("Name", "名称"), list, "/name");
            field(ctx, lines, ctx.locale.text("Tracks", "曲目数"), list, "/music_count");
            field(ctx, lines, ctx.locale.text("Description", "简介"), list, "/description");
            field(ctx, lines, ctx.locale.text("Note", "备注"), list, "/note");
            field(ctx, lines, ctx.locale.text("Shared", "共享"), list, "/shared");
            field(ctx, lines, ctx.locale.text("Can rename", "可改名"), data, "/can_rename");
            field(ctx, lines, ctx.locale.text("Can delete", "可删除"), data, "/can_delete");
        }
        PlaylistCommand::Create { .. } | PlaylistCommand::Confirm { .. } => {
            lines.push(message!(
                ctx,
                "Playlist saved: {} ({})",
                "歌单已保存：{}（{}）",
                string(data, "/name")?,
                string(data, "/id")?
            ));
        }
        PlaylistCommand::Import { .. } => {
            field(
                ctx,
                lines,
                ctx.locale.text("Total", "总条目"),
                data,
                "/preview/total_entries",
            );
            field(
                ctx,
                lines,
                ctx.locale.text("Matched", "已匹配"),
                data,
                "/preview/matched_entries",
            );
            field(
                ctx,
                lines,
                ctx.locale.text("Skipped", "已跳过"),
                data,
                "/preview/skipped_entries",
            );
            if let Some(id) = data["draft_id"].as_str() {
                ctx.hint(lines, ctx.locale.text("Save", "保存"), ["playlist", "confirm", id]);
                ctx.hint(lines, ctx.locale.text("Discard", "放弃"), ["playlist", "cancel", id]);
            } else {
                lines.push(
                    ctx.locale
                        .text(
                            "No matching tracks. No draft was created.",
                            "没有匹配的曲目，未创建草稿。",
                        )
                        .into(),
                );
            }
        }
        PlaylistCommand::Export { .. } => {
            field(
                ctx,
                lines,
                ctx.locale.text("Exported to", "导出文件"),
                data,
                "/output_path",
            );
            field(
                ctx,
                lines,
                ctx.locale.text("Written", "已写入"),
                data,
                "/written_entries",
            );
            field(
                ctx,
                lines,
                ctx.locale.text("Excluded", "未导出"),
                data,
                "/excluded_entries",
            );
        }
        PlaylistCommand::Favorite { .. } => {
            let id = string(data, "/musiclist_id")?;
            field(
                ctx,
                lines,
                ctx.locale.text("Local favorite ID", "本机收藏 ID"),
                data,
                "/musiclist_id",
            );
            match string(data, "/initial_update")? {
                "started" => update::summary(lines, &decode(required(data, "/update")?)?, ctx),
                "existing" => lines.push(ctx.locale.text("Already favorited.", "已收藏。").into()),
                "start_failed" => {
                    lines.push(
                        ctx.locale
                            .text(
                                "Favorite saved. Initial sync could not start.",
                                "收藏已保存，首次同步未能启动。",
                            )
                            .into(),
                    );
                    ctx.hint(lines, ctx.locale.text("Retry", "重试"), ["playlist", "sync", id]);
                }
                _ => return Err(anyhow!("unexpected initial update")),
            }
        }
        PlaylistCommand::Share { .. } => field(ctx, lines, ctx.locale.text("Shared", "共享"), data, "/shared"),
        PlaylistCommand::Edit(_) => lines.push(ctx.locale.text("Playlist updated.", "已更新歌单。").into()),
        PlaylistCommand::Delete { .. } => lines.push(ctx.locale.text("Playlist deleted.", "已删除歌单。").into()),
        PlaylistCommand::Append { .. } => lines.push(ctx.locale.text("Track appended.", "已添加曲目。").into()),
        PlaylistCommand::Remove { .. } => lines.push(ctx.locale.text("Entry removed.", "已移除条目。").into()),
        PlaylistCommand::Move { .. } => lines.push(ctx.locale.text("Entry moved.", "已移动条目。").into()),
        PlaylistCommand::Cancel { .. } => lines.push(ctx.locale.text("Draft discarded.", "已放弃草稿。").into()),
        PlaylistCommand::Unfavorite { .. } => lines.push(ctx.locale.text("Favorite removed.", "已取消收藏。").into()),
    }
    Ok(())
}
