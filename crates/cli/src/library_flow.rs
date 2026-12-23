//! Human library selection, using the same source and library commands as scripts.
use std::io::{self, Write};

use anyhow::{Context as _, Result};
use lianyin_local_ipc::contract::{CliCommand, CollectionPage, LibraryCommand, LibraryListScope, SourceCommand};
use lianyin_share::structs::external_source::{
    ExternalLibraryScope, ExternalSourceConnection, ExternalSourceKind, ExternalSourceScope, ExternalSourceSummary,
};

use super::{
    output,
    terminal::{Terminal, query},
};

pub(super) async fn select(ctx: &output::Context) -> Result<Option<CliCommand>> {
    let mut terminal = Terminal::new(ctx.locale);
    let mount_choice = if crate::LOCAL_PREVIEW { "4" } else { "5" };
    loop {
        writeln!(
            io::stdout(),
            "{}",
            if crate::LOCAL_PREVIEW {
                ctx.locale.text(
                    "1 Local folder\n2 WebDAV\n3 Navidrome\n4 Network folder (NAS or MusicFS mounted on this device)\n0 Back",
                    "1 本地文件夹\n2 WebDAV\n3 Navidrome\n4 网络文件夹（已挂载到本机，如 NAS、MusicFS）\n0 返回",
                )
            } else {
                ctx.locale.text(
                    "1 Local folder\n2 WebDAV\n3 Navidrome\n4 Another Lianyin device\n5 Network folder (NAS or MusicFS mounted on this device)\n0 Back",
                    "1 本地文件夹\n2 WebDAV\n3 Navidrome\n4 其它涟音设备\n5 网络文件夹（已挂载到本机，如 NAS、MusicFS）\n0 返回",
                )
            }
        )?;
        match terminal.ask("Library source", "曲库来源", Some("1")).await?.as_str() {
            "0" => return Ok(None),
            choice if choice == "1" || choice == mount_choice => {
                let path = terminal.ask("Music directory", "音乐目录", None).await?;
                if path.is_empty() {
                    continue;
                }
                return local(path, choice == mount_choice).await.map(Some);
            }
            choice @ ("2" | "3") => {
                let kind = if choice == "2" {
                    ExternalSourceKind::WebDav
                } else {
                    ExternalSourceKind::Navidrome
                };
                if let Some(command) = external(&mut terminal, kind).await? {
                    return Ok(Some(command));
                }
            }
            "4" if !crate::LOCAL_PREVIEW => {
                if let Some(command) = super::connect_flow::library(&mut terminal, ctx).await? {
                    return Ok(Some(command));
                }
            }
            _ => {}
        }
    }
}

async fn external(terminal: &mut Terminal, kind: ExternalSourceKind) -> Result<Option<CliCommand>> {
    loop {
        let Some(source) = connection(terminal, kind).await? else {
            return Ok(None);
        };
        let Some(scope) = scope(terminal, &source).await? else {
            continue;
        };
        let name = terminal.ask("Library name", "曲库名称", Some(&source.name)).await?;
        return Ok(Some(CliCommand::Library(LibraryCommand::AddExternal {
            name,
            source_id: source.id,
            scope,
            auto_update: true,
        })));
    }
}

async fn connection(terminal: &mut Terminal, kind: ExternalSourceKind) -> Result<Option<ExternalSourceSummary>> {
    let mut cursor = None;
    let mut previous = Vec::new();
    loop {
        let data = query(CliCommand::Source(SourceCommand::List(CollectionPage {
            cursor: cursor.clone(),
            limit: 50,
        })))
        .await?;
        let sources: Vec<ExternalSourceSummary> = serde_json::from_value(data["items"].clone())?;
        let sources: Vec<_> = sources.into_iter().filter(|source| source.kind == kind).collect();
        for (index, source) in sources.iter().enumerate() {
            writeln!(io::stdout(), "{}. {} ({})", index + 1, source.name, source.server_url)?;
        }
        writeln!(
            io::stdout(),
            "{}",
            terminal.locale.text("0 New connection · q Back", "0 新建连接 · q 返回")
        )?;
        let next = data["next_cursor"].as_str();
        if next.is_some() {
            writeln!(io::stdout(), "{}", terminal.locale.text("n Next page", "n 下一页"))?;
        }
        if !previous.is_empty() {
            writeln!(io::stdout(), "{}", terminal.locale.text("b Previous page", "b 上一页"))?;
        }
        let choice = terminal.ask("Connection", "连接", None).await?;
        if choice == "q" {
            return Ok(None);
        }
        if choice == "b" && !previous.is_empty() {
            cursor = previous.pop().unwrap();
            continue;
        }
        if choice == "n" && next.is_some() {
            previous.push(cursor.clone());
            cursor = next.map(str::to_owned);
            continue;
        }
        if choice == "0" {
            let name = terminal.ask("Connection name", "连接名称", None).await?;
            let server_url = terminal.ask("Server URL", "服务地址", None).await?;
            let username = terminal.ask("Username", "用户名", None).await?;
            let password = super::source::prompt_password(terminal.locale)?;
            let data = query(CliCommand::Source(SourceCommand::Add {
                name,
                connection: ExternalSourceConnection {
                    kind,
                    server_url,
                    username,
                    password,
                    music_folder_id: None,
                },
            }))
            .await?;
            return Ok(Some(serde_json::from_value(data)?));
        }
        if let Some(source) = choice
            .parse::<usize>()
            .ok()
            .and_then(|i| i.checked_sub(1))
            .and_then(|i| sources.get(i))
        {
            return Ok(Some(source.clone()));
        }
    }
}

async fn scope(terminal: &mut Terminal, source: &ExternalSourceSummary) -> Result<Option<ExternalLibraryScope>> {
    let mut path = None;
    let mut cursor = None;
    let mut previous = Vec::new();
    loop {
        let data = query(CliCommand::Source(SourceCommand::Browse {
            source_id: source.id.clone(),
            path: path.clone(),
            page: CollectionPage {
                cursor: cursor.clone(),
                limit: 50,
            },
        }))
        .await?;
        let entries: Vec<ExternalSourceScope> = serde_json::from_value(data["entries"].clone())?;
        let current = data["current_path"].as_str().context("missing current path")?;
        writeln!(io::stdout(), "{}", if current.is_empty() { "/" } else { current })?;
        writeln!(
            io::stdout(),
            "{}",
            terminal
                .locale
                .text("0 Use this scope · q Back", "0 使用当前范围 · q 返回")
        )?;
        let items = entries
            .iter()
            .map(|entry| (entry.id.clone(), entry.name.clone()))
            .collect::<Vec<_>>();
        for (index, label) in super::terminal::distinct_labels(&items, false).iter().enumerate() {
            writeln!(io::stdout(), "{}. {}", index + 1, label)?;
        }
        let parent = data["parent_path"].as_str();
        let next = data["next_cursor"].as_str();
        if parent.is_some() {
            writeln!(
                io::stdout(),
                "{}",
                terminal.locale.text("p Parent directory", "p 上级目录")
            )?;
        }
        if next.is_some() {
            writeln!(io::stdout(), "{}", terminal.locale.text("n Next page", "n 下一页"))?;
        }
        if !previous.is_empty() {
            writeln!(io::stdout(), "{}", terminal.locale.text("b Previous page", "b 上一页"))?;
        }
        let answer = terminal.ask("Scope", "范围", None).await?;
        match answer.as_str() {
            "q" => return Ok(None),
            "0" => {
                return Ok(Some(match source.kind {
                    ExternalSourceKind::WebDav => ExternalLibraryScope::WebDav {
                        path: current.to_owned(),
                    },
                    ExternalSourceKind::Navidrome => ExternalLibraryScope::Navidrome {
                        music_folder_id: path.clone(),
                    },
                }));
            }
            "p" if parent.is_some() => {
                path = parent.map(str::to_owned);
                cursor = None;
                previous.clear();
            }
            "n" if next.is_some() => {
                previous.push(cursor.clone());
                cursor = next.map(str::to_owned);
            }
            "b" if !previous.is_empty() => cursor = previous.pop().unwrap(),
            _ => {
                if let Some(entry) = answer
                    .parse::<usize>()
                    .ok()
                    .and_then(|i| i.checked_sub(1))
                    .and_then(|i| entries.get(i))
                {
                    if source.kind == ExternalSourceKind::Navidrome {
                        return Ok(Some(ExternalLibraryScope::Navidrome {
                            music_folder_id: Some(entry.id.clone()),
                        }));
                    }
                    path = Some(entry.id.clone());
                    cursor = None;
                    previous.clear();
                }
            }
        }
    }
}

// Re-entering a saved local root observes it; it does not start another scan.
async fn local(path: String, network_mount: bool) -> Result<CliCommand> {
    let canonical = dunce::canonicalize(&path)?;
    let mut cursor = None;
    loop {
        let data = query(CliCommand::Library(LibraryCommand::List {
            ids: Vec::new(),
            scope: LibraryListScope::Root,
            cursor,
            limit: 50,
        }))
        .await?;
        let items: Vec<lianyin_share::structs::library::Library> = serde_json::from_value(data["items"].clone())?;
        for library in items {
            if library.private.external.is_none()
                && library.private.source.is_none()
                && std::path::Path::new(&library.meta.path) == canonical
            {
                return Ok(CliCommand::Library(LibraryCommand::ScanStatus {
                    library_id: Some(library.meta.id),
                    cursor: None,
                    limit: 50,
                }));
            }
        }
        if data["has_more"] != true {
            break;
        }
        cursor = Some(serde_json::from_value(data["next_cursor"].clone())?);
    }
    Ok(CliCommand::Library(LibraryCommand::Add { path, network_mount }))
}
