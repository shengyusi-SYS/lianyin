//! Queue edits bind the displayed queue and the selected occurrence once.
use anyhow::{Context as _, Result};
use lianyin_local_ipc::contract::{CliCommand, PlaybackCommand, PlaybackSource, QueueCommand};
use lianyin_share::structs::{
    invoke::{QueueInsertPosition, ZoneQueueAddSource},
    music::MusicListEntryId,
    playlist_order::{PlaylistEditableAuthoritySnapshot, PlaylistMoveAuthorityGuard, PlaylistMoveTarget},
    zone_control::{ZoneEntryRef, ZoneQueueReadVersion, ZoneTarget},
};
use std::io::{self, Write};

use super::{
    content_flow,
    output::Context,
    queue::{QueueArgs, QueueSubcommand},
    terminal::{Pick, Terminal, query},
};

pub(super) async fn select(args: &QueueArgs, ctx: &Context) -> Result<Option<CliCommand>> {
    let mut terminal = Terminal::new(ctx.locale);
    let (zone, host) = match &args.command {
        QueueSubcommand::Select { zone, host, .. }
        | QueueSubcommand::Add { zone, host, .. }
        | QueueSubcommand::Remove { zone, host, .. }
        | QueueSubcommand::Rename { zone, host, .. }
        | QueueSubcommand::Delete { zone, host, .. }
        | QueueSubcommand::Reorder { zone, host, .. }
        | QueueSubcommand::Save { zone, host, .. }
        | QueueSubcommand::ClearOthers { zone, host, .. } => (zone.clone(), *host),
        QueueSubcommand::Copy {
            source_zone,
            source_host,
            ..
        } => (source_zone.clone(), *source_host),
        QueueSubcommand::Move(args) => (args.zone.clone(), args.host),
        _ => (None, None),
    };
    let status = query(CliCommand::Playback(PlaybackCommand::Status { zone, host })).await?;
    let target: ZoneTarget = serde_json::from_value(status["target"].clone()).context("No region selected")?;
    if matches!(&args.command, QueueSubcommand::Select { .. }) {
        return Ok(content_flow::pick_queue(&mut terminal, ctx, &target)
            .await?
            .map(|queue_id| {
                CliCommand::Queue(QueueCommand::Select {
                    zone: Some(target.zone_id.clone()),
                    host: Some(target.host_endpoint_id),
                    queue_id,
                })
            }));
    }
    if matches!(
        &args.command,
        QueueSubcommand::Rename { .. }
            | QueueSubcommand::Delete { .. }
            | QueueSubcommand::Reorder { .. }
            | QueueSubcommand::Copy { .. }
            | QueueSubcommand::Save { .. }
    ) {
        let supplied = match &args.command {
            QueueSubcommand::Rename { queue_id, .. }
            | QueueSubcommand::Delete { queue_id, .. }
            | QueueSubcommand::Reorder { queue_id, .. }
            | QueueSubcommand::Copy { queue_id, .. }
            | QueueSubcommand::Save { queue_id, .. } => queue_id.clone(),
            _ => unreachable!(),
        };
        let workspace_edit = matches!(
            &args.command,
            QueueSubcommand::Delete { .. } | QueueSubcommand::Reorder { .. }
        );
        let (queue_id, shown_revision) = match supplied {
            Some(id) => (id, None),
            None if workspace_edit => match content_flow::pick_workspace_queue(&mut terminal, ctx, &target).await? {
                Some((id, revision)) => (id, Some(revision)),
                None => return Ok(None),
            },
            None => match content_flow::pick_queue(&mut terminal, ctx, &target).await? {
                Some(id) => (id, None),
                None => return Ok(None),
            },
        };
        let command = match &args.command {
            QueueSubcommand::Rename {
                name, expected_name, ..
            } => {
                let expected_name = match expected_name {
                    Some(name) => name.clone(),
                    None => queue_name(&target, &queue_id).await?,
                };
                QueueCommand::Rename {
                    zone: Some(target.zone_id.clone()),
                    host: Some(target.host_endpoint_id),
                    queue_id,
                    expected_name: Some(expected_name),
                    name: match name {
                        Some(name) => name.clone(),
                        None => terminal.ask("Queue name", "队列名称", None).await?,
                    },
                }
            }
            QueueSubcommand::Delete { expected_revision, .. } => QueueCommand::Delete {
                zone: Some(target.zone_id.clone()),
                host: Some(target.host_endpoint_id),
                expected_revision: expected_revision.or(shown_revision),
                queue_id,
            },
            QueueSubcommand::Reorder {
                expected_revision,
                before_queue_id,
                ..
            } => QueueCommand::Reorder {
                zone: Some(target.zone_id.clone()),
                host: Some(target.host_endpoint_id),
                expected_revision: expected_revision.or(shown_revision),
                queue_id,
                before_queue_id: before_queue_id.clone(),
            },
            QueueSubcommand::Copy {
                zone,
                host,
                expected_revision,
                expected_version,
                name,
                ..
            } => {
                let version = match expected_version {
                    Some(version) => version.clone(),
                    None => {
                        let page = query(CliCommand::Queue(QueueCommand::Tracks {
                            zone: Some(target.zone_id.clone()),
                            host: Some(target.host_endpoint_id),
                            queue_id: Some(queue_id.clone()),
                            expected_version: None,
                            offset: 0,
                            limit: 1,
                        }))
                        .await?;
                        serde_json::from_value(page["version"].clone())?
                    }
                };
                QueueCommand::Copy {
                    queue_id,
                    source_zone: Some(target.zone_id.clone()),
                    source_host: Some(target.host_endpoint_id),
                    expected_version: Some(version),
                    zone: zone.clone(),
                    host: *host,
                    expected_revision: *expected_revision,
                    name: name.clone(),
                }
            }
            QueueSubcommand::Save {
                name, expected_version, ..
            } => QueueCommand::Save {
                zone: Some(target.zone_id.clone()),
                host: Some(target.host_endpoint_id),
                expected_version: match expected_version {
                    Some(version) => Some(version.clone()),
                    None => {
                        let page = query(CliCommand::Queue(QueueCommand::Tracks {
                            zone: Some(target.zone_id.clone()),
                            host: Some(target.host_endpoint_id),
                            queue_id: Some(queue_id.clone()),
                            expected_version: None,
                            offset: 0,
                            limit: 1,
                        }))
                        .await?;
                        Some(serde_json::from_value(page["version"].clone())?)
                    }
                },
                queue_id,
                name: match name {
                    Some(name) => name.clone(),
                    None => terminal.ask("Collection name", "歌单名称", None).await?,
                },
            },
            _ => unreachable!(),
        };
        return Ok(Some(CliCommand::Queue(command)));
    }
    let queue_id = match &args.command {
        QueueSubcommand::Add { queue_id, .. } | QueueSubcommand::Remove { queue_id, .. } => queue_id.clone(),
        QueueSubcommand::Move(args) => args.queue_id.clone(),
        _ => return Ok(None),
    };
    let queue_id = match queue_id.or_else(|| status["selected_queue_id"].as_str().map(str::to_owned)) {
        Some(id) => id,
        None => match content_flow::pick_queue(&mut terminal, ctx, &target).await? {
            Some(id) => id,
            None => return Ok(None),
        },
    };
    let name = if status["selected_queue_id"] == queue_id {
        status["selected_queue_name"].as_str().unwrap_or(&queue_id)
    } else {
        &queue_id
    };
    writeln!(io::stdout(), "{}: {name}", ctx.locale.text("Editing queue", "编辑队列"))?;
    if status["player"]["music_list_id"]
        .as_str()
        .is_some_and(|id| id != queue_id)
    {
        if let Some(name) = status["playing_queue_name"].as_str() {
            writeln!(
                io::stdout(),
                "{}: {name}",
                ctx.locale.text("Playing queue", "正在播放的队列")
            )?;
        }
    }
    let command = match &args.command {
        QueueSubcommand::Add { next, .. } => {
            let Some(content) = content_flow::pick_content(&mut terminal, ctx, false, &target).await? else {
                return Ok(None);
            };
            QueueCommand::Add {
                zone: Some(target.zone_id.clone()),
                host: Some(target.host_endpoint_id),
                queue_id: Some(queue_id),
                source: match content.source {
                    PlaybackSource::Queue {
                        queue_id,
                        source_target,
                        entry_id,
                        ..
                    } => ZoneQueueAddSource::Entry {
                        entry: ZoneEntryRef {
                            target: source_target.context("missing selected Queue source")?,
                            queue_id,
                            entry_id: entry_id.context("missing selected Queue entry")?,
                        },
                    },
                    _ => ZoneQueueAddSource::Music {
                        selection: content.selection,
                        music_id: content.music_id.context("missing selected music")?,
                        endpoint_id: None,
                    },
                },
                position: if *next {
                    QueueInsertPosition::Next
                } else {
                    QueueInsertPosition::End
                },
            }
        }
        QueueSubcommand::Remove { .. } => {
            let Some((entry_id, _)) = entry(&mut terminal, &queue_id, None, &target).await? else {
                return Ok(None);
            };
            QueueCommand::Remove {
                zone: Some(target.zone_id.clone()),
                host: Some(target.host_endpoint_id),
                queue_id: Some(queue_id),
                entry_id,
            }
        }
        QueueSubcommand::Move(args) => {
            let (entry_id, context) = match &args.entry_id {
                Some(id) => {
                    let data = query(CliCommand::Queue(QueueCommand::Tracks {
                        zone: Some(target.zone_id.clone()),
                        host: Some(target.host_endpoint_id),
                        queue_id: Some(queue_id.clone()),
                        expected_version: None,
                        offset: 0,
                        limit: 1,
                    }))
                    .await?;
                    let authority: Option<PlaylistEditableAuthoritySnapshot> =
                        serde_json::from_value(data["editable_authority"].clone())?;
                    (id.clone(), authority.map(|authority| authority.authority_guard()))
                }
                None => match entry(&mut terminal, &queue_id, None, &target).await? {
                    Some(id) => id,
                    None => return Ok(None),
                },
            };
            let destination = if let Some(target) = args.destination.target() {
                target
            } else {
                let labels = [
                    ("First", "最前"),
                    ("Last", "最后"),
                    ("Before an entry", "某条曲目前"),
                    ("After an entry", "某条曲目后"),
                ]
                .map(|(en, zh)| ctx.locale.text(en, zh).to_owned());
                match terminal.choose(&labels, false, false).await? {
                    Pick::Item(0) => PlaylistMoveTarget::Head,
                    Pick::Item(1) => PlaylistMoveTarget::Tail,
                    Pick::Item(side) => {
                        let Some((id, _)) = entry(&mut terminal, &queue_id, Some(&entry_id), &target).await? else {
                            return Ok(None);
                        };
                        if side == 2 {
                            PlaylistMoveTarget::Before(id)
                        } else {
                            PlaylistMoveTarget::After(id)
                        }
                    }
                    _ => return Ok(None),
                }
            };
            QueueCommand::Move {
                zone: Some(target.zone_id.clone()),
                host: Some(target.host_endpoint_id),
                context: Some(context.context("Queue is not ready for editing")?),
                queue_id: Some(queue_id),
                entry_id,
                target: destination,
            }
        }
        _ => return Ok(None),
    };
    Ok(Some(CliCommand::Queue(command)))
}

async fn entry(
    terminal: &mut Terminal,
    queue_id: &str,
    exclude: Option<&MusicListEntryId>,
    target: &ZoneTarget,
) -> Result<Option<(MusicListEntryId, Option<PlaylistMoveAuthorityGuard>)>> {
    let mut offset = 0;
    let mut previous = Vec::new();
    let mut version: Option<ZoneQueueReadVersion> = None;
    loop {
        let data = query(CliCommand::Queue(QueueCommand::Tracks {
            zone: Some(target.zone_id.clone()),
            host: Some(target.host_endpoint_id),
            expected_version: version.clone(),
            queue_id: Some(queue_id.to_owned()),
            offset,
            limit: 20,
        }))
        .await?;
        version = Some(serde_json::from_value(data["version"].clone())?);
        let rows = data["items"].as_array().context("missing queue entries")?;
        let mut choices = Vec::new();
        for (index, row) in rows.iter().enumerate() {
            let id: MusicListEntryId = serde_json::from_value(row["entry_id"].clone())?;
            if Some(&id) == exclude {
                continue;
            }
            choices.push((
                id,
                format!(
                    "#{} · {}",
                    u64::from(offset) + index as u64 + 1,
                    content_flow::track_label(row)?
                ),
            ));
        }
        let labels: Vec<_> = choices.iter().map(|(_, label)| label.clone()).collect();
        match terminal
            .choose_page(&labels, data["has_more"] == true, !previous.is_empty(), false)
            .await?
        {
            Pick::Item(index) => {
                let authority: Option<PlaylistEditableAuthoritySnapshot> =
                    serde_json::from_value(data["editable_authority"].clone())?;
                return Ok(Some((
                    choices.remove(index).0,
                    authority.map(|authority| authority.authority_guard()),
                )));
            }
            Pick::Next => {
                previous.push(offset);
                offset = content_flow::next_offset(&data)?;
            }
            Pick::Previous => {
                if let Some(prior) = previous.pop() {
                    offset = prior;
                }
            }
            _ => return Ok(None),
        }
    }
}

async fn queue_name(target: &ZoneTarget, queue: &str) -> Result<String> {
    let mut offset = 0;
    loop {
        let data = query(CliCommand::Queue(QueueCommand::List {
            zone: Some(target.zone_id.clone()),
            host: Some(target.host_endpoint_id),
            offset,
            limit: 20,
        }))
        .await?;
        if let Some(name) = data["items"]
            .as_array()
            .context("missing Queue directory")?
            .iter()
            .find(|item| item["id"] == queue)
            .and_then(|item| item["name"].as_str())
        {
            return Ok(name.trim().to_owned());
        }
        anyhow::ensure!(data["has_more"] == true, "Queue no longer exists");
        offset = content_flow::next_offset(&data)?;
    }
}
