use super::*;
use lianyin_local_ipc::contract::{CatalogUpdateSummary, LibraryListScope, SourceCommand, SubscriptionCommand};
use lianyin_share::structs::{
    external_source::AddExternalLibraryReturn,
    invoke::{CatalogInitialUpdate, CatalogLibraryCreated, LibraryInitialScan},
    music::MusicMeta,
};

pub(super) fn source(lines: &mut Vec<String>, data: &Value, command: &SourceCommand, ctx: &Context) -> Result<()> {
    match command {
        SourceCommand::List(_) => {
            for item in array(data, "/items")? {
                lines.push(format!(
                    "{}  {} ({})",
                    string(item, "/id")?,
                    string(item, "/name")?,
                    text(required(item, "/kind")?)
                ));
                field(ctx, lines, ctx.locale.text("  Server", "  服务器"), item, "/server_url");
            }
            page_footer(lines, data, &CliCommand::Source(command.clone()), ctx)?;
        }
        SourceCommand::Browse { source_id, .. } => {
            field(ctx, lines, ctx.locale.text("Connection", "连接"), data, "/source_id");
            field(
                ctx,
                lines,
                ctx.locale.text("Current path", "当前路径"),
                data,
                "/current_path",
            );
            field(
                ctx,
                lines,
                ctx.locale.text("Parent path", "上级路径"),
                data,
                "/parent_path",
            );
            scopes(lines, array(data, "/entries")?, ctx)?;
            page_footer(lines, data, &CliCommand::Source(command.clone()), ctx)?;
            // WebDAV returns the current directory; Navidrome returns an empty path.
            let path = string(data, "/current_path")?;
            if path.is_empty() {
                ctx.hint(
                    lines,
                    ctx.locale.text("Import all folders", "导入全部文件夹"),
                    ["library", "add-external", "--source-id", source_id, "--navidrome-all"],
                );
                ctx.hint(
                    lines,
                    ctx.locale.text("Import one folder", "导入指定文件夹"),
                    [
                        "library",
                        "add-external",
                        "--source-id",
                        source_id,
                        "--music-folder-id",
                        "<FOLDER-ID>",
                    ],
                );
            } else {
                ctx.hint(
                    lines,
                    ctx.locale.text("Import this folder", "导入当前文件夹"),
                    [
                        "library",
                        "add-external",
                        "--source-id",
                        source_id,
                        "--webdav-path",
                        path,
                    ],
                );
                ctx.hint(
                    lines,
                    ctx.locale.text("Browse a subfolder", "浏览子文件夹"),
                    ["source", "browse", "--source-id", source_id, "--path", "<PATH>"],
                );
            }
        }
        SourceCommand::Check { .. } => {
            lines.push(ctx.locale.text("Connection available.", "连接可用。").into());
            scopes(lines, array(data, "/scopes")?, ctx)?;
        }
        SourceCommand::Add { .. } => {
            lines.push(message!(
                ctx,
                "Connection saved: {}",
                "连接已保存：{}",
                string(data, "/id")?
            ));
            field(ctx, lines, ctx.locale.text("Name", "名称"), data, "/name");
            field(ctx, lines, ctx.locale.text("Kind", "类型"), data, "/kind");
            field(ctx, lines, ctx.locale.text("Server", "服务器"), data, "/server_url");
            let id = string(data, "/id")?;
            ctx.hint(
                lines,
                ctx.locale.text("Browse folders", "浏览文件夹"),
                ["source", "browse", "--source-id", id],
            );
            let flag = match string(data, "/kind")? {
                "WebDav" | "webdav" => "--webdav-path",
                _ => "--music-folder-id",
            };
            ctx.hint(
                lines,
                ctx.locale.text("Add a folder from the results", "从结果中添加文件夹"),
                ["library", "add-external", "--source-id", id, flag, "<FOLDER>"],
            );
        }
        SourceCommand::UpdateAuth(params) => lines.push(message!(
            ctx,
            "Connection credentials updated: {}",
            "连接凭据已更新：{}",
            params.source_id
        )),
        SourceCommand::Remove { source_id } => lines.push(message!(
            ctx,
            "Connection removed: {source_id}",
            "连接已移除：{source_id}"
        )),
    }
    Ok(())
}

fn scopes(lines: &mut Vec<String>, entries: &[Value], ctx: &Context) -> Result<()> {
    if entries.is_empty() {
        lines.push(ctx.locale.text("No scopes in this result.", "暂无可用目录。").into());
    }
    for entry in entries {
        lines.push(format!("{}  {}", string(entry, "/id")?, string(entry, "/name")?));
    }
    Ok(())
}

pub(super) fn library(lines: &mut Vec<String>, data: &Value, command: &LibraryCommand, ctx: &Context) -> Result<()> {
    match command {
        LibraryCommand::List { ids, scope, .. } => {
            let scope = if !ids.is_empty() {
                message!(ctx, "selected IDs: {}", "指定 ID：{}", ids.join(", "))
            } else {
                match scope {
                    LibraryListScope::Any => ctx.locale.text("all libraries", "全部曲库").into(),
                    LibraryListScope::Root => ctx.locale.text("root libraries", "根曲库").into(),
                    LibraryListScope::Parent { parent_id } => {
                        message!(ctx, "direct children of {parent_id}", "{parent_id} 的直接子级")
                    }
                }
            };
            lines.push(message!(ctx, "Scope: {scope}", "范围：{scope}"));
            let items = array(data, "/items")?;
            lines.push(message!(ctx, "Libraries on this page: {}", "本页曲库：{}", items.len()));
            for library in items {
                library_row(lines, library, ctx)?;
                if library["parent_id"].is_null() && library["private"]["is_default"] != true {
                    if library["private"]["source"].is_null() && library["private"]["external"].is_null() {
                        field(
                            ctx,
                            lines,
                            ctx.locale.text("  Network mount", "  网络挂载"),
                            library,
                            "/private/scan_policy/network_mount",
                        );
                    }
                    if let Some(policy) = library.pointer("/private/scan_policy/retention") {
                        root_retention(ctx, lines, decode(policy)?);
                    }
                }
            }
            page_footer(lines, data, &CliCommand::Library(command.clone()), ctx)?;
        }
        LibraryCommand::Add { .. } => {
            let id = string(data, "/library_id")?;
            lines.push(message!(ctx, "Library created: {id}", "曲库已创建：{id}"));
            match decode::<LibraryInitialScan>(required(data, "/initial_scan")?)? {
                LibraryInitialScan::Started => lines.push(ctx.locale.text("Scanning…", "正在扫描…").into()),
                LibraryInitialScan::AlreadyRunning => {
                    lines.push(ctx.locale.text("A scan is already running.", "扫描已在进行。").into())
                }
                LibraryInitialScan::StartFailed => {
                    lines.push(
                        ctx.locale
                            .text(
                                "Scan did not start; the library is saved.",
                                "曲库已保存，扫描未能启动。",
                            )
                            .into(),
                    );
                    ctx.hint(
                        lines,
                        ctx.locale.text("Retry", "重试"),
                        ["library", "scan", "--library-id", id],
                    );
                }
            }
            if data["initial_scan"] != "StartFailed" {
                let mut words = vec!["library", "scan-wait", "--library-id", id];
                if let Some(activity) = data["scan"]["activity_id"].as_str() {
                    words.extend(["--activity-id", activity]);
                }
                ctx.hint(lines, ctx.locale.text("Wait", "等待完成"), words);
            }
        }
        LibraryCommand::AddExternal { .. } => {
            let created: AddExternalLibraryReturn = decode(data)?;
            lines.push(message!(
                ctx,
                "Library created: {}",
                "曲库已创建：{}",
                created.library_id
            ));
            if created.update_start_failed {
                initial_update_failed(lines, &created.library_id, ctx);
            } else if let Some(view) = created.update {
                update::summary(lines, &CatalogUpdateSummary::from(&view), ctx);
            } else {
                lines.push(ctx.locale.text("Using the saved library.", "沿用已保存的曲库。").into());
                update_hint(lines, &created.library_id, ctx);
            }
        }
        LibraryCommand::Scan { library_id } => {
            lines.push(message!(ctx, "Scan started: {library_id}", "扫描已启动：{library_id}"));
            let receipt: lianyin_share::structs::invoke::LibraryScanSubmission = decode(required(data, "/scan")?)?;
            match receipt {
                lianyin_share::structs::invoke::LibraryScanSubmission::Local { activity_id } => {
                    lines.push(message!(ctx, "Activity: {activity_id}", "扫描活动：{activity_id}"));
                    ctx.hint(
                        lines,
                        ctx.locale.text("Wait", "等待完成"),
                        [
                            "library",
                            "scan-wait",
                            "--library-id",
                            library_id,
                            "--activity-id",
                            &activity_id,
                        ],
                    );
                }
                lianyin_share::structs::invoke::LibraryScanSubmission::CatalogUpdate { operation_id } => {
                    lines.push(message!(
                        ctx,
                        "Catalog update: {operation_id}",
                        "目录更新：{operation_id}"
                    ));
                    ctx.hint(
                        lines,
                        ctx.locale.text("Wait", "等待完成"),
                        [
                            "update",
                            "wait",
                            "--library-id",
                            library_id,
                            "--operation-id",
                            &operation_id,
                        ],
                    );
                }
            }
        }
        LibraryCommand::ScanAll => {
            let accepted = array(data, "/accepted_root_ids")?;
            let skipped = array(data, "/skipped_busy_root_ids")?;
            lines.push(message!(ctx, "Scans submitted: {}", "已提交扫描：{}", accepted.len()));
            for id in accepted {
                lines.push(format!("  {}", text(id)));
            }
            lines.push(message!(
                ctx,
                "Skipped busy roots: {}",
                "已在扫描的根曲库：{}",
                skipped.len()
            ));
            for id in skipped {
                lines.push(format!("  {}", text(id)));
            }
            ctx.hint(
                lines,
                ctx.locale.text("Progress", "查看进度"),
                ["library", "scan-status"],
            );
        }
        LibraryCommand::ScanStop {
            library_id,
            activity_id,
        } => {
            use lianyin_share::structs::library::RootScanStopReturn;
            match decode::<RootScanStopReturn>(data)? {
                RootScanStopReturn::Stopping(_) => lines.push(
                    ctx.locale
                        .text(
                            "Stopping file discovery; finishing the metadata work already queued.",
                            "正在停止文件枚举，已提交的资料读取继续完成。",
                        )
                        .into(),
                ),
                RootScanStopReturn::EnumerationFinished(_) => lines.push(
                    ctx.locale
                        .text(
                            "File discovery has finished; queued metadata work continues.",
                            "文件枚举已结束，已提交的资料读取继续完成。",
                        )
                        .into(),
                ),
                RootScanStopReturn::Rejected(reason) => {
                    anyhow::bail!("unexpected successful stop rejection: {reason:?}")
                }
            }
            ctx.hint(
                lines,
                ctx.locale.text("Wait", "等待完成"),
                [
                    "library",
                    "scan-wait",
                    "--library-id",
                    library_id,
                    "--activity-id",
                    activity_id,
                ],
            );
        }
        LibraryCommand::ScanStatus {
            library_id: Some(_), ..
        } => {
            let status: lianyin_share::structs::library::RootScanStatus = decode(data)?;
            let current = &status.snapshot;
            lines.push(message!(
                ctx,
                "Root: {}; currently {}",
                "根曲库：{}；当前{}",
                current.root_library_id,
                if current.is_busy {
                    ctx.locale.text("busy", "忙碌")
                } else {
                    ctx.locale.text("idle", "空闲")
                }
            ));
            lines.push(message!(
                ctx,
                "Current content: {} total, {} completed, {} failed",
                "当前内容：共 {}，已完成 {}，失败 {}",
                current.total_count,
                current.completed_count,
                current.failed_count
            ));
            match status.activity {
                Some(activity) => {
                    use lianyin_share::structs::library::RootScanPhase;
                    let phase = match activity.phase {
                        RootScanPhase::Enumerating => ctx.locale.text("Finding files", "正在查找文件"),
                        RootScanPhase::Stopping => ctx.locale.text("Stopping file discovery", "正在停止文件枚举"),
                        RootScanPhase::Scraping => ctx.locale.text("Reading metadata", "正在读取资料"),
                        RootScanPhase::Finished => ctx.locale.text("Finished", "已完成"),
                    };
                    lines.push(message!(
                        ctx,
                        "Activity {}: {phase}",
                        "扫描活动 {}：{phase}",
                        activity.activity_id
                    ));
                    if let Some(failure) = activity.scan_failure {
                        lines.push(message!(ctx, "Scan failed: {failure}", "扫描失败：{failure}"));
                    }
                    if activity.scan_stopped {
                        lines.push(
                            ctx.locale
                                .text(
                                    "File discovery stopped. Scan again to find remaining files.",
                                    "文件枚举已停止，重新扫描可查找剩余文件。",
                                )
                                .into(),
                        );
                    }
                    if let Some(result) = activity.result {
                        lines.push(message!(
                            ctx,
                            "Library content when finished: {} total, {} completed, {} failed",
                            "完成时曲库内容：共 {}，已完成 {}，失败 {}",
                            result.total_count,
                            result.completed_count,
                            result.failed_count
                        ));
                    }
                }
                None => lines.push(ctx.locale.text("No recent scan result.", "暂无近期扫描结果。").into()),
            }
        }
        LibraryCommand::ScanStatus { library_id: None, .. } => {
            for item in array(data, "/items")? {
                let busy: bool = decode(required(item, "/is_busy")?)?;
                let failed: u64 = decode(required(item, "/failed_count")?)?;
                let state = if busy {
                    ctx.locale.text("Busy", "忙碌")
                } else if failed > 0 {
                    ctx.locale.text("Idle with failures", "空闲，存在失败项")
                } else {
                    ctx.locale.text("Idle", "空闲")
                };
                let id = string(item, "/root_library_id")?;
                lines.push(format!("{id}  {state}"));
                for (label, pointer) in [
                    (ctx.locale.text("  Total", "  总数"), "/total_count"),
                    (ctx.locale.text("  Completed", "  已完成"), "/completed_count"),
                    (ctx.locale.text("  Failed", "  失败"), "/failed_count"),
                ] {
                    field(ctx, lines, label, item, pointer);
                }
                if !busy && failed > 0 {
                    ctx.hint(
                        lines,
                        ctx.locale.text("  Retry", "  重试"),
                        ["library", "scan", "--library-id", id],
                    );
                }
            }
            page_footer(lines, data, &CliCommand::Library(command.clone()), ctx)?;
        }
        LibraryCommand::Tracks { library_id, .. } | LibraryCommand::Search { library_id, .. } => {
            lines.push(match library_id {
                Some(id) => message!(ctx, "Scope: {id} (direct members)", "范围：{id}（直接成员）"),
                None => ctx.locale.text("Scope: all tracks", "范围：全部曲目").into(),
            });
            let items = array(data, "/items")?;
            lines.push(message!(ctx, "Tracks on this page: {}", "本页曲目：{}", items.len()));
            for item in items {
                let music: MusicMeta = decode(item)?;
                lines.push(format!("{}  {} — {}", music.id, music.title, music.artist));
                lines.push(message!(ctx, "  Album: {}", "  专辑：{}", music.album));
            }
            field(
                ctx,
                lines,
                ctx.locale.text("Matching records", "匹配记录"),
                data,
                "/total",
            );
            page_footer(lines, data, &CliCommand::Library(command.clone()), ctx)?;
        }
        LibraryCommand::Remove { library_id } => {
            lines.push(message!(
                ctx,
                "Library removed: {library_id}. Saved metadata and music files are retained.",
                "曲库已移除：{library_id}。已保存资料及音乐文件保留。"
            ));
        }
        LibraryCommand::SetScanPolicy { library_id, .. }
        | LibraryCommand::SetAutoUpdate { library_id, .. }
        | LibraryCommand::SetShared { library_id, .. } => {
            lines.push(message!(
                ctx,
                "Library settings saved: {library_id}",
                "曲库设置已保存：{library_id}"
            ));
            record(ctx, lines, data);
        }
    }
    Ok(())
}

fn library_row(lines: &mut Vec<String>, library: &Value, ctx: &Context) -> Result<()> {
    lines.push(format!(
        "{}  {}",
        string(library, "/meta/id")?,
        string(library, "/meta/name")?
    ));
    for (label, pointer) in [
        (ctx.locale.text("  Path", "  路径"), "/meta/path"),
        (ctx.locale.text("  Tracks", "  曲目"), "/stats/music_count"),
        (ctx.locale.text("  Shared", "  已共享"), "/private/shared"),
        (ctx.locale.text("  Connection", "  连接"), "/private/external/source_id"),
        (
            ctx.locale.text("  Source device", "  来源设备"),
            "/private/source/origin_display_name",
        ),
        (ctx.locale.text("  Source type", "  来源类型"), "/private/external/kind"),
    ] {
        field(ctx, lines, label, library, pointer);
    }
    Ok(())
}

pub(super) fn subscription(
    lines: &mut Vec<String>,
    data: &Value,
    command: &SubscriptionCommand,
    ctx: &Context,
) -> Result<()> {
    match command {
        SubscriptionCommand::Browse {
            endpoint_id, parent_id, ..
        } => {
            lines.push(message!(
                ctx,
                "Device scope: {}",
                "设备范围：{}",
                endpoint_id
                    .as_deref()
                    .unwrap_or(ctx.locale.text("all available devices", "全部可用设备"))
            ));
            if let Some(parent) = parent_id {
                lines.push(message!(ctx, "Direct children of: {parent}", "直接子级：{parent}"));
            }
            if data.get("partial").and_then(Value::as_bool) == Some(true) {
                lines.push(
                    ctx.locale
                        .text(
                            "Partial results: some devices could not be read; see failed entries across the pages.",
                            "结果不完整：部分设备读取失败，失败项列在分页结果中。",
                        )
                        .into(),
                );
            }
            for item in array(data, "/items")? {
                if parent_id.is_some() {
                    library_row(lines, item, ctx)?;
                } else {
                    lines.push(message!(
                        ctx,
                        "Device: {}  {}",
                        "设备：{}  {}",
                        string(item, "/endpoint_id")?,
                        string(item, "/display_name")?
                    ));
                    match string(item, "/status")? {
                        "library" => library_row(lines, required(item, "/library")?, ctx)?,
                        "empty" => lines.push(ctx.locale.text("  No shared libraries.", "  暂无共享曲库。").into()),
                        "failed" => lines.push(message!(
                            ctx,
                            "  Read failed: {}",
                            "  读取失败：{}",
                            text(required(item, "/error")?)
                        )),
                        value => return Err(anyhow!("unknown subscription row status: {value}")),
                    }
                }
            }
            page_footer(lines, data, &CliCommand::Subscription(command.clone()), ctx)?;
        }
        SubscriptionCommand::Add { .. } => {
            let created: CatalogLibraryCreated = decode(data)?;
            match created.initial_update {
                CatalogInitialUpdate::Existing => {
                    lines.push(message!(
                        ctx,
                        "Existing subscription: {}.",
                        "已存在订阅：{}。",
                        created.library_id
                    ));
                    update_hint(lines, &created.library_id, ctx);
                }
                CatalogInitialUpdate::Started(view) => {
                    lines.push(message!(
                        ctx,
                        "Subscription saved: {}",
                        "订阅已保存：{}",
                        created.library_id
                    ));
                    update::summary(lines, &CatalogUpdateSummary::from(&view), ctx);
                }
                CatalogInitialUpdate::StartFailed => {
                    lines.push(message!(
                        ctx,
                        "Subscription saved: {}",
                        "订阅已保存：{}",
                        created.library_id
                    ));
                    initial_update_failed(lines, &created.library_id, ctx);
                }
            }
        }
        SubscriptionCommand::Remove { library_id } => {
            lines.push(message!(
                ctx,
                "Subscription removed: {library_id}. Saved metadata and playlists are retained.",
                "订阅已移除：{library_id}。已保存资料及播放列表保留。"
            ));
        }
    }
    Ok(())
}

fn update_hint(lines: &mut Vec<String>, id: &str, ctx: &Context) {
    ctx.hint(
        lines,
        ctx.locale.text("Progress", "查看进度"),
        ["update", "status", "--library-id", id],
    );
}

fn initial_update_failed(lines: &mut Vec<String>, id: &str, ctx: &Context) {
    lines.push(
        ctx.locale
            .text(
                "Library saved. Initial update could not start.",
                "曲库已保存，首次更新未能启动。",
            )
            .into(),
    );
    ctx.hint(
        lines,
        ctx.locale.text("Retry", "重试"),
        ["update", "start", "--library-id", id],
    );
}

pub(super) fn resources(
    lines: &mut Vec<String>,
    data: &Value,
    command: &lianyin_local_ipc::contract::ResourceCommand,
    ctx: &Context,
) -> Result<()> {
    use lianyin_local_ipc::contract::ResourceCommand;
    match command {
        ResourceCommand::List { .. } => {
            let rows = data.as_array().ok_or_else(|| anyhow!("expected audio sources"))?;
            if rows.is_empty() {
                lines.push(ctx.locale.text("No audio sources.", "暂无音源。").into());
            }
            for source in rows {
                let shared = if source["published"].as_bool() == Some(true) {
                    ctx.locale.text(" (shared)", "（已分享）")
                } else {
                    ""
                };
                lines.push(format!(
                    "{}{}  {}",
                    string(source, "/name")?,
                    shared,
                    string(source, "/id")?
                ));
            }
        }
        ResourceCommand::Add { .. } => lines.push(format!("{}  {}", string(data, "/name")?, string(data, "/id")?)),
        ResourceCommand::Share { published: true, .. } => {
            lines.push(ctx.locale.text("Source shared.", "已分享音源。").into())
        }
        ResourceCommand::Share { published: false, .. } => {
            lines.push(ctx.locale.text("Sharing stopped.", "已停止分享。").into())
        }
        ResourceCommand::Remove { .. } => lines.push(ctx.locale.text("Source removed.", "已移除音源。").into()),
    }
    Ok(())
}
