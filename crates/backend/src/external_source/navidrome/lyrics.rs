//! Translate OpenSubsonic tracks at the protocol boundary. A cue index belongs to
//! its own track, and its inclusive offsets address the exact UTF-8 cueLine value.
use std::{sync::LazyLock, time::Duration};

use lianyin_media::{
    ParsedLyrics,
    lyrics::{attach_variant, select_lyrics},
};
use lianyin_share::structs::lyrics::{LyricCue, LyricLine, LyricRole, LyricsSource};
use moka::future::Cache;
use serde_json::Value;

use super::{ExternalSourceConnection, ExternalSourceError, json, request};

async fn supports_enhanced(connection: &ExternalSourceConnection) -> Option<bool> {
    static CAPABILITIES: LazyLock<Cache<String, bool>> = LazyLock::new(|| {
        Cache::builder()
            .max_capacity(64)
            .time_to_live(Duration::from_secs(3600))
            .build()
    });
    CAPABILITIES
        .optionally_get_with(connection.server_url.clone(), async {
            let probe = request(connection, "getOpenSubsonicExtensions").ok()?;
            match json(probe).await {
                Ok(result) => Some(entries(&result["openSubsonicExtensions"]).iter().any(|extension| {
                    extension["name"] == "songLyrics" && entries(&extension["versions"]).contains(&Value::from(2))
                })),
                Err(ExternalSourceError::Missing) => Some(false),
                Err(_) => None,
            }
        })
        .await
}

pub(crate) struct LyricsResponse {
    pub lyrics: Option<ParsedLyrics>,
    pub capabilities_known: bool,
}

pub(crate) async fn auxiliary_lyrics(
    connection: &ExternalSourceConnection,
    native: &str,
) -> anyhow::Result<LyricsResponse> {
    let mut query = request(connection, "getLyricsBySongId")?.query(&[("id", native)]);
    let enhanced = supports_enhanced(connection).await;
    if enhanced == Some(true) {
        query = query.query(&[("enhanced", true)]);
    }
    let response = json(query).await?;
    Ok(LyricsResponse {
        lyrics: select_lyrics(
            candidates(entries(&response["lyricsList"]["structuredLyrics"])),
            |doc| doc,
        ),
        capabilities_known: enhanced.is_some(),
    })
}

fn entries(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}

fn candidates(tracks: &[Value]) -> Vec<ParsedLyrics> {
    let mut result = Vec::new();
    for track in tracks
        .iter()
        .filter(|t| matches!(t["kind"].as_str(), None | Some("main")))
    {
        let mut lines = timed_lines(track);
        let document = if lines.is_empty() {
            let plain = entries(&track["line"])
                .iter()
                .filter_map(|l| l["value"].as_str())
                .collect::<Vec<_>>()
                .join("\n");
            if plain.trim().is_empty() {
                continue;
            }
            ParsedLyrics::from_text(LyricsSource::Navidrome, &plain)
        } else {
            for layer in tracks {
                let role = match layer["kind"].as_str() {
                    Some("translation") => LyricRole::Translation,
                    Some("pronunciation") => LyricRole::Pronunciation,
                    _ => continue,
                };
                attach_layer(&mut lines, timed_lines(layer), role);
            }
            ParsedLyrics::from_lines(LyricsSource::Navidrome, lines)
        };
        result.push(document);
    }
    result
}

fn timed_lines(track: &Value) -> Vec<LyricLine> {
    if track["synced"] != true {
        return Vec::new();
    }
    let offset = track["offset"].as_f64().unwrap_or_default().round() as i64;
    let time = |value: &Value| {
        value
            .as_u64()
            .map(|ms| ms.saturating_add_signed(offset.saturating_neg()))
    };
    let language = track["lang"].as_str().filter(|tag| !matches!(*tag, "" | "xxx" | "und"));
    let source = entries(&track["line"]);
    let mut layers = vec![Vec::new(); source.len()];
    for layer in entries(&track["cueLine"]) {
        if let Some(group) = layer["index"]
            .as_u64()
            .and_then(|i| layers.get_mut(usize::try_from(i).ok()?))
        {
            group.push(layer);
        }
    }
    let mut lines = Vec::with_capacity(source.len());
    for (line, group) in source.iter().zip(layers) {
        let Some(start_ms) = time(&line["start"]) else { continue };
        let end_ms = time(&line["end"]).filter(|end| *end > start_ms);
        let mut parent = None;
        for layer in group {
            let Some(text) = layer["value"].as_str().filter(|s| !s.is_empty()) else {
                continue;
            };
            let start = time(&layer["start"]).unwrap_or(start_ms);
            let cues = entries(&layer["cue"])
                .iter()
                .filter_map(|cue| {
                    let from = u32::try_from(cue["byteStart"].as_u64()?).ok()?;
                    let to = u32::try_from(cue["byteEnd"].as_u64()?).ok()?.checked_add(1)?;
                    if from >= to || text.get(from as usize..to as usize)? != cue["value"].as_str()? {
                        return None;
                    }
                    let start_ms = time(&cue["start"])?;
                    Some(LyricCue {
                        start_ms,
                        end_ms: time(&cue["end"]).filter(|end| *end > start_ms),
                        byte_start: from,
                        byte_end: to,
                    })
                })
                .collect();
            // The protocol orders the main layer first within a split line.
            lines.push(LyricLine {
                start_ms: start,
                end_ms: time(&layer["end"]).or(end_ms).filter(|end| *end > start),
                text: text.into(),
                cues,
                language: language.map(str::to_owned),
                agent: layer["agentId"].as_str().map(str::to_owned),
                background_of_ms: parent,
                ..Default::default()
            });
            parent.get_or_insert(start);
        }
        if parent.is_none()
            && let Some(value) = line["value"].as_str().filter(|s| !s.is_empty())
        {
            lines.push(LyricLine {
                start_ms,
                end_ms,
                text: value.into(),
                language: language.map(str::to_owned),
                ..Default::default()
            });
        }
    }
    lines.sort_by_key(|l| (l.start_ms, l.background_of_ms.is_some()));
    lines
}

fn attach_layer(lines: &mut [LyricLine], layer: Vec<LyricLine>, role: LyricRole) {
    for other in layer {
        let past = lines.partition_point(|line| line.start_ms <= other.start_ms);
        let (before, after) = lines.split_at_mut(past);
        let same_part = |line: &&mut LyricLine| line.background_of_ms.is_some() == other.background_of_ms.is_some();
        let Some(line) = before
            .iter_mut()
            .rev()
            .find(same_part)
            .filter(|line| line.start_ms == other.start_ms || line.end_ms.is_some_and(|end| end > other.start_ms))
            .or_else(|| {
                after
                    .iter_mut()
                    .find(same_part)
                    .filter(|line| other.end_ms.is_some_and(|end| end > line.start_ms))
            })
        else {
            continue;
        };
        attach_variant(line, role, other);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn navidrome_lyrics_keep_lines_without_enhanced_data_or_with_invalid_word_ranges() {
        let tracks = json!([
            {"synced":false,"line":[{"value":"one"},{"value":"two"}]},
            {"synced":true,"line":[{"start":0,"value":"逐"},{"start":1000,"value":"行"}],
             "cueLine":[{"index":0,"value":"逐","cue":[{"start":0,"byteStart":0,"byteEnd":1,"value":"逐"}]}]}
        ]);
        let received = candidates(entries(&tracks));
        assert_eq!(received[0].plain_text, "one\ntwo");
        let lines = &received[1].lines;
        assert_eq!(lines.len(), 2);
        assert!(lines.iter().all(|line| line.cues.is_empty()));
        assert_eq!(lines[1].text, "行");
    }
}
