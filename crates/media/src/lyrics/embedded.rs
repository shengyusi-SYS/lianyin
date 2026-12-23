//! Interpret roles while the file's tags are still together. The rest of
//! the player sees one document, never container-specific frames or keys.
use id3::frame::{SynchronisedLyricsType, TimestampFormat};
use lianyin_share::structs::lyrics::{LyricLine, LyricRole, LyricsSource, LyricsStatus};
use std::io::Seek;
use symphonia::core::{
    io::{MediaSourceStream, SeekBuffered},
    meta::{StandardTagKey, Tag},
};

use super::{
    ParsedLyrics, attach_variant, select_lyrics,
    selection::{excerpt, matching_line},
    timed_text,
};

#[derive(Default)]
pub(crate) struct LyricsTags {
    main: Vec<ParsedLyrics>,
    original: Vec<ParsedLyrics>,
    uslt: Vec<String>,
    timing: Vec<Timing>,
    layers: Vec<(LyricRole, Vec<LyricLine>)>,
}

// Text tags can be stored as-is. SYLT only has timed syllables, so delay
// serialization until we know whether they supply the body or just its cues.
enum Timing {
    Text(ParsedLyrics),
    Sylt(Vec<LyricLine>),
}

#[derive(Clone, Copy)]
pub(crate) enum Field {
    Main,
    Uslt,
    Original,
    Timing,
    Variant(LyricRole),
}

impl Field {
    // Also classify fields on cover-only reads to keep lyrics out of extra_tags.
    pub(crate) fn of(tag: &Tag) -> Option<Self> {
        if tag.std_key == Some(StandardTagKey::Lyrics) {
            return Some(if tag.key.starts_with("USLT") {
                Self::Uslt
            } else {
                Self::Main
            });
        }
        if tag.std_key.is_some() {
            return None;
        }
        let key = tag.key.strip_prefix("com.apple.iTunes:").unwrap_or(&tag.key);
        match key.to_ascii_uppercase().as_str() {
            "LYRICS" | "UNSYNCEDLYRICS" | "©LYR" => Some(Self::Main),
            "SYNCEDLYRICS" => Some(Self::Timing),
            "LYRICS_ORIGINAL" => Some(Self::Original),
            "LYRICS_TRANSLATION" => Some(Self::Variant(LyricRole::Translation)),
            "LYRICS_ROMANIZATION" => Some(Self::Variant(LyricRole::Pronunciation)),
            _ => None,
        }
    }

    fn described(description: &str, default: Self) -> Self {
        match description.trim().to_ascii_lowercase().as_str() {
            "original" => Self::Original,
            "translation" => Self::Variant(LyricRole::Translation),
            "romanization" => Self::Variant(LyricRole::Pronunciation),
            _ => default,
        }
    }
}

impl LyricsTags {
    pub(crate) fn push(&mut self, field: Field, value: &str) {
        if matches!(field, Field::Uslt) {
            // Symphonia exposes the language but drops the USLT descriptor.
            self.uslt.push(value.into());
        } else {
            self.add(field, ParsedLyrics::from_text(LyricsSource::Embedded, value), "");
        }
    }

    fn add(&mut self, field: Field, parsed: ParsedLyrics, language: &str) {
        match field {
            Field::Main | Field::Uslt => self.main.push(parsed),
            Field::Original => self.original.push(parsed),
            Field::Timing => self.timing.push(Timing::Text(parsed)),
            Field::Variant(role) => self.add_layer(role, parsed.lines, language),
        }
    }

    fn add_layer(&mut self, role: LyricRole, mut lines: Vec<LyricLine>, language: &str) {
        if lines.is_empty() {
            return;
        }
        if !language.is_empty() && !language.eq_ignore_ascii_case("xxx") {
            for line in &mut lines {
                line.language = Some(language.into());
            }
        }
        self.layers.push((role, lines));
    }

    /// Reuse the already-open probe stream, including its buffered prefix.
    /// A damaged optional tag must not discard the container's readable text.
    pub(crate) fn read_id3(&mut self, mut stream: MediaSourceStream) {
        if stream.seek_buffered(0) != 0 && stream.rewind().is_err() {
            return;
        }
        let Ok(tag) = id3::partial_tag_ok(id3::Tag::read_from2(stream)) else {
            return;
        };
        if tag.lyrics().next().is_some() {
            self.uslt.clear();
        }
        for lyrics in tag.lyrics() {
            let field = Field::described(&lyrics.description, Field::Main);
            self.add(
                field,
                ParsedLyrics::from_text(LyricsSource::Embedded, &lyrics.text),
                &lyrics.lang,
            );
        }
        for lyrics in tag.synchronised_lyrics() {
            if lyrics.timestamp_format != TimestampFormat::Ms || lyrics.content_type != SynchronisedLyricsType::Lyrics {
                continue;
            }
            let lines = syllable_lines(&lyrics.content);
            if let Field::Variant(role) = Field::described(&lyrics.description, Field::Timing) {
                self.add_layer(role, lines, &lyrics.lang);
            } else if !lines.is_empty() {
                self.timing.push(Timing::Sylt(lines));
            }
        }
    }

    pub(crate) fn finish(mut self) -> Option<ParsedLyrics> {
        self.main.extend(
            self.uslt
                .iter()
                .map(|text| ParsedLyrics::from_text(LyricsSource::Embedded, text)),
        );
        self.main.append(&mut self.original);
        let mut body = select_lyrics(self.main, |doc| doc);
        let mut overlays = Vec::new();
        for track in self.timing {
            match track {
                Timing::Text(doc) if supplies_body(body.as_ref(), &doc.lines) => body = Some(doc),
                Timing::Sylt(lines) if supplies_body(body.as_ref(), &lines) => {
                    let timed = ParsedLyrics::from_lines(LyricsSource::Embedded, lines);
                    if timed.status == LyricsStatus::Synced || body.is_none() {
                        body = Some(timed);
                    }
                }
                Timing::Text(ParsedLyrics { lines, .. }) | Timing::Sylt(lines) => overlays.push(lines),
            }
        }
        let mut body = body?;
        if body.lines.is_empty() || (overlays.is_empty() && self.layers.is_empty()) {
            return Some(body);
        }
        let mut changed = false;
        for timing in overlays {
            for line in timing {
                if line.cues.is_empty() {
                    continue;
                }
                if let Some(i) = matching_line(&body.lines, line.start_ms) {
                    let target = &mut body.lines[i];
                    if target.cues.is_empty() && target.text == line.text {
                        target.cues = line.cues;
                        target.end_ms = line.end_ms.or(target.end_ms);
                        changed = true;
                    }
                }
            }
        }
        for (role, lines) in self.layers {
            for line in lines {
                if let Some(i) = matching_line(&body.lines, line.start_ms) {
                    changed |= attach_variant(&mut body.lines[i], role, line);
                }
            }
        }
        if !changed {
            return Some(body);
        }
        let enriched = ParsedLyrics::from_lines(body.source, body.lines);
        if enriched
            .lines
            .iter()
            .any(|l| !l.cues.is_empty() || !l.variants.is_empty())
        {
            return Some(enriched);
        }
        // If the size limit removed every enhancement, keep the original
        // compact representation, including its unlabelled bilingual lines.
        Some(ParsedLyrics::from_text_with_hint(
            body.source,
            &body.raw_text,
            Some(body.format),
        ))
    }
}

// A separate clock may replace a missing or demonstrably shorter edition,
// but never shorten the body or replace unrelated plain text.
fn supplies_body(body: Option<&ParsedLyrics>, lines: &[LyricLine]) -> bool {
    if lines.is_empty() {
        return false;
    }
    match body {
        Some(doc) if doc.status == LyricsStatus::Synced => excerpt(&doc.lines, lines),
        Some(doc) if doc.status == LyricsStatus::Plain => doc
            .plain_text
            .split_whitespace()
            .eq(lines.iter().flat_map(|l| l.text.split_whitespace())),
        _ => true,
    }
}

fn syllable_lines(content: &[(u32, String)]) -> Vec<LyricLine> {
    let mut lines = Vec::new();
    let mut text = String::new();
    let mut marks = Vec::new();
    let mut flush = |text: &mut String, marks: &mut Vec<(u64, usize)>| {
        let (value, cues) = timed_text(text, marks);
        if let Some(first) = cues.first() {
            lines.push(LyricLine {
                start_ms: first.start_ms,
                text: value,
                cues,
                ..Default::default()
            });
        }
        text.clear();
        marks.clear();
    };
    for (ms, segment) in content {
        for part in segment.split_inclusive(['\r', '\n']) {
            let word = part.trim_end_matches(['\r', '\n']);
            if !word.is_empty() {
                marks.push((u64::from(*ms), text.len()));
                text.push_str(word);
            }
            if word.len() != part.len() {
                flush(&mut text, &mut marks);
            }
        }
    }
    flush(&mut text, &mut marks);
    lines.sort_by_key(|l| l.start_ms);
    lines
}
