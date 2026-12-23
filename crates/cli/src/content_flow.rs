//! Bounded content browsing. A displayed row carries the existing domain identity.
use anyhow::{Context as _, Result};
use lianyin_local_ipc::contract::{
    CliCommand, CollectionPage, CollectionTrack, LibraryCommand, LibraryListScope, PlaybackCommand, PlaybackSource,
    QueueCommand,
};
use lianyin_share::structs::{
    invoke::PlaylistTrackEntry,
    music::{MusicId, MusicMeta},
    zone_control::{ZoneQueueReadVersion, ZoneTarget},
};
use serde_json::Value;
use std::io::{self, Write};

use super::{
    output::Context,
    terminal::{Pick, Terminal, query},
};

const PAGE: u32 = 20;

pub(super) struct Content {
    pub(super) source: PlaybackSource,
    pub(super) music_id: Option<MusicId>,
    pub(super) selection: Option<lianyin_share::structs::music::TrackSelection>,
}

#[derive(Clone)]
pub(super) enum TrackScope {
    Search(String),
    Library(String),
    Collection(String),
    Queue(String),
}

impl TrackScope {
    fn whole(&self) -> Option<PlaybackSource> {
        match self {
            Self::Search(_) => None,
            Self::Library(id) => Some(PlaybackSource::Library {
                library_id: id.clone(),
                include_children: false,
                music_id: None,
            }),
            Self::Collection(id) => Some(PlaybackSource::Collection {
                collection_id: id.clone(),
                track: None,
            }),
            Self::Queue(id) => Some(PlaybackSource::Queue {
                queue_id: id.clone(),
                source_target: None,
                expected_version: None,
                entry_id: None,
            }),
        }
    }

    fn content(&self, row: &Value) -> Result<Content> {
        let (source, music_id) = match self {
            Self::Collection(id) | Self::Queue(id) => {
                let entry: PlaylistTrackEntry = serde_json::from_value(row.clone())?;
                let source = match self {
                    Self::Collection(_) => PlaybackSource::Collection {
                        collection_id: id.clone(),
                        track: Some(CollectionTrack::Entry(entry.entry_id)),
                    },
                    _ => PlaybackSource::Queue {
                        queue_id: id.clone(),
                        source_target: None,
                        expected_version: None,
                        entry_id: Some(entry.entry_id),
                    },
                };
                (source, entry.music_id)
            }
            Self::Search(_) | Self::Library(_) => {
                let music: MusicMeta = serde_json::from_value(row.clone())?;
                let source = match self {
                    Self::Library(id) => PlaybackSource::Library {
                        library_id: id.clone(),
                        include_children: false,
                        music_id: Some(music.id.clone()),
                    },
                    _ => PlaybackSource::Music {
                        music_id: music.id.clone(),
                    },
                };
                (source, music.id)
            }
        };
        Ok(Content {
            source,
            selection: row.get("selection").cloned().map(serde_json::from_value).transpose()?,
            music_id: Some(music_id),
        })
    }
}

pub(super) fn track_label(row: &Value) -> Result<String> {
    let music = row.get("music").unwrap_or(row);
    let title = music["title"].as_str().context("missing track title")?;
    let fields = [
        title,
        music["artist"].as_str().unwrap_or(""),
        music["album"].as_str().unwrap_or(""),
        music["source"].as_str().unwrap_or(""),
    ];
    Ok(fields
        .into_iter()
        .filter(|value| !value.is_empty())
        .collect::<Vec<_>>()
        .join(" · "))
}

pub(super) async fn pick_content(
    terminal: &mut Terminal,
    ctx: &Context,
    allow_whole: bool,
    target: &ZoneTarget,
) -> Result<Option<Content>> {
    loop {
        let labels = [
            ("Search songs", "搜索歌曲"),
            ("Libraries", "曲库"),
            ("Collections", "歌单"),
            ("Queues", "队列"),
        ]
        .map(|(en, zh)| ctx.locale.text(en, zh).to_owned());
        let scope = match terminal.choose(&labels, false, false).await? {
            Pick::Item(0) => {
                let keyword = terminal
                    .ask("Title or artist (empty to go back)", "曲名或歌手（留空返回）", None)
                    .await?;
                if keyword.is_empty() {
                    continue;
                }
                Some(TrackScope::Search(keyword))
            }
            Pick::Item(kind) => pick_container(terminal, ctx, kind, target)
                .await?
                .map(|(scope, _)| scope),
            Pick::Back => return Ok(None),
            _ => continue,
        };
        if let Some(scope) = scope {
            if let Some(content) = tracks(terminal, &scope, allow_whole, target).await? {
                return Ok(Some(content));
            }
        }
    }
}

async fn pick_container(
    terminal: &mut Terminal,
    ctx: &Context,
    kind: usize,
    target: &ZoneTarget,
) -> Result<Option<(TrackScope, Option<u64>)>> {
    let mut cursor = Value::Null;
    let mut offset = 0;
    let mut previous = Vec::new();
    loop {
        let command = match kind {
            1 => CliCommand::Library(LibraryCommand::List {
                ids: vec![],
                scope: LibraryListScope::Any,
                cursor: serde_json::from_value(cursor.clone())?,
                limit: PAGE,
            }),
            2 => CliCommand::Playback(PlaybackCommand::Collections(CollectionPage {
                cursor: serde_json::from_value(cursor.clone())?,
                limit: PAGE,
            })),
            _ => CliCommand::Queue(QueueCommand::List {
                host: Some(target.host_endpoint_id),
                zone: Some(target.zone_id.clone()),
                offset,
                limit: PAGE,
            }),
        };
        let data = query(command).await?;
        let rows = data["items"].as_array().context("missing content list")?;
        if kind == 3 && rows.is_empty() && offset == 0 {
            writeln!(
                io::stdout(),
                "{}: {}",
                ctx.locale.text("Start a queue", "开始播放后即可编辑队列"),
                ctx.command(["play"])
            )?;
            return Ok(None);
        }
        let items: Vec<_> = rows
            .iter()
            .map(|row| match kind {
                1 => &row["meta"],
                2 => &row["music_list"],
                _ => row,
            })
            .collect();
        let labels = named_labels(&items, ctx)?;
        match terminal
            .choose_page(&labels, data["has_more"] == true, !previous.is_empty(), false)
            .await?
        {
            Pick::Item(index) => {
                let id = items[index]["id"].as_str().context("missing content ID")?.to_owned();
                writeln!(io::stdout(), "{}", labels[index])?;
                let scope = match kind {
                    1 => TrackScope::Library(id),
                    2 => TrackScope::Collection(id),
                    _ => TrackScope::Queue(id),
                };
                return Ok(Some((scope, data["workspace_revision"].as_u64())));
            }
            Pick::Next => {
                previous.push((cursor.clone(), offset));
                cursor = data["next_cursor"].clone();
                offset = next_offset(&data)?;
            }
            Pick::Previous => {
                if let Some((old_cursor, old_offset)) = previous.pop() {
                    cursor = old_cursor;
                    offset = old_offset;
                }
            }
            Pick::Back => return Ok(None),
            _ => {}
        }
    }
}

/// IDs appear only for ambiguous names, or when explicitly requested.
pub(super) fn named_labels(items: &[&Value], ctx: &Context) -> Result<Vec<String>> {
    let items = items
        .iter()
        .map(|item| {
            Ok((
                item["id"].as_str().context("missing ID")?.to_owned(),
                item["name"].as_str().context("missing name")?.to_owned(),
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(super::terminal::distinct_labels(&items, ctx.details))
}

pub(super) fn next_offset(data: &Value) -> Result<u32> {
    // Cursor pages do not use this value.
    match data["next_offset"].as_u64() {
        Some(offset) => Ok(u32::try_from(offset)?),
        None if !data["next_cursor"].is_null() => Ok(0),
        None => anyhow::bail!("missing continuation for content page"),
    }
}

async fn tracks(
    terminal: &mut Terminal,
    scope: &TrackScope,
    allow_whole: bool,
    target: &ZoneTarget,
) -> Result<Option<Content>> {
    let mut cursor = Value::Null;
    let mut offset = 0;
    let mut previous = Vec::new();
    let mut queue_version: Option<ZoneQueueReadVersion> = None;
    loop {
        let command = match scope {
            TrackScope::Search(keyword) => CliCommand::Library(LibraryCommand::Search {
                library_id: None,
                keyword: keyword.clone(),
                offset,
                limit: PAGE,
            }),
            TrackScope::Library(id) => CliCommand::Library(LibraryCommand::Tracks {
                library_id: Some(id.clone()),
                cursor: serde_json::from_value(cursor.clone())?,
                limit: PAGE,
            }),
            TrackScope::Collection(id) => CliCommand::Playback(PlaybackCommand::CollectionTracks {
                collection_id: id.clone(),
                offset,
                limit: PAGE,
            }),
            TrackScope::Queue(id) => CliCommand::Queue(QueueCommand::Tracks {
                zone: Some(target.zone_id.clone()),
                host: Some(target.host_endpoint_id),
                expected_version: queue_version.clone(),
                queue_id: Some(id.clone()),
                offset,
                limit: PAGE,
            }),
        };
        let data = query(command).await?;
        if matches!(scope, TrackScope::Queue(_)) {
            queue_version = Some(serde_json::from_value(data["version"].clone())?);
        }
        let rows = data["items"].as_array().context("missing tracks")?;
        let mut labels = rows.iter().map(track_label).collect::<Result<Vec<_>>>()?;
        for (index, label) in labels.iter_mut().enumerate() {
            if matches!(scope, TrackScope::Collection(_) | TrackScope::Queue(_)) {
                *label = format!("#{} · {label}", u64::from(offset) + index as u64 + 1);
            } else if rows
                .iter()
                .filter(|row| track_label(row).is_ok_and(|text| text == *label))
                .count()
                > 1
            {
                *label = format!("{label} ({})", rows[index]["id"].as_str().context("missing music ID")?);
            }
        }
        let whole = scope.whole().filter(|_| allow_whole);
        match terminal
            .choose_page(&labels, data["has_more"] == true, !previous.is_empty(), whole.is_some())
            .await?
        {
            Pick::Item(index) => {
                let mut content = scope.content(&rows[index])?;
                if let PlaybackSource::Queue {
                    source_target,
                    expected_version,
                    ..
                } = &mut content.source
                {
                    *source_target = Some(target.clone());
                    *expected_version = queue_version.clone();
                }
                return Ok(Some(content));
            }
            Pick::All => {
                let mut content = whole.map(|source| Content {
                    source,
                    music_id: None,
                    selection: None,
                });
                if let Some(Content {
                    source:
                        PlaybackSource::Queue {
                            source_target,
                            expected_version,
                            ..
                        },
                    ..
                }) = &mut content
                {
                    *source_target = Some(target.clone());
                    *expected_version = queue_version.clone();
                }
                return Ok(content);
            }
            Pick::Next => {
                previous.push((cursor.clone(), offset));
                cursor = data["next_cursor"].clone();
                offset = next_offset(&data)?;
            }
            Pick::Previous => {
                if let Some((old_cursor, old_offset)) = previous.pop() {
                    cursor = old_cursor;
                    offset = old_offset;
                }
            }
            Pick::Back => return Ok(None),
        }
    }
}

pub(super) async fn pick_queue(terminal: &mut Terminal, ctx: &Context, target: &ZoneTarget) -> Result<Option<String>> {
    match pick_container(terminal, ctx, 3, target).await? {
        Some((TrackScope::Queue(id), _)) => Ok(Some(id)),
        _ => Ok(None),
    }
}

pub(super) async fn pick_workspace_queue(
    terminal: &mut Terminal,
    ctx: &Context,
    target: &ZoneTarget,
) -> Result<Option<(String, u64)>> {
    match pick_container(terminal, ctx, 3, target).await? {
        Some((TrackScope::Queue(id), revision)) => Ok(Some((id, revision.context("missing workspace revision")?))),
        _ => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn cli_ux_queue_choice_keeps_the_selected_occurrence_and_retained_music() {
        // Two rows may display the same resolved metadata; submission uses the
        // selected occurrence and its retained member target, not music.id.
        let retained: MusicId = "0192c61f-4bbb-7000-8000-000000000001".parse().unwrap();
        let resolved: MusicId = "0192c61f-4bbb-7000-8000-000000000002".parse().unwrap();
        let first = PlaylistTrackEntry {
            live_source: None,
            entry_id: "0192c61f-4bbb-7000-8000-000000000003".parse().unwrap(),
            sort_order: 0,
            music_id: retained.clone(),
            music: MusicMeta {
                id: resolved,
                title: "Same title".into(),
                ..Default::default()
            },
        };
        let second = PlaylistTrackEntry {
            live_source: None,
            entry_id: "0192c61f-4bbb-7000-8000-000000000004".parse().unwrap(),
            sort_order: 1,
            ..first.clone()
        };
        let scope = TrackScope::Queue("queue-a".into());
        assert_eq!(
            track_label(&json!(first)).unwrap(),
            track_label(&json!(second)).unwrap()
        );
        let chosen = scope.content(&json!(second)).unwrap();
        assert_eq!(chosen.music_id, Some(retained));
        assert_eq!(
            chosen.source,
            PlaybackSource::Queue {
                queue_id: "queue-a".into(),
                source_target: None,
                expected_version: None,
                entry_id: Some(second.entry_id)
            }
        );
    }
}
