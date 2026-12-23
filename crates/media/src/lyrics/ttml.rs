//! Music TTML (AMLL and Apple). Timing, agents and line references belong to the parser.
use lianyin_share::structs::lyrics::{LyricCue, LyricLine, LyricRole, LyricVariant};
use ttml_processor::model::{SubLyricContent, Syllable};

use super::ParseError;

pub(super) fn is_document(raw: &str, xml: Option<&roxmltree::Document<'_>>) -> bool {
    if let Some(doc) = xml {
        return doc.root_element().has_tag_name("tt");
    }
    // Route damaged documents to the parser too, so the UI never shows the markup.
    let text = raw.trim_start();
    text.starts_with("<?xml")
        || text
            .strip_prefix("<tt")
            .is_some_and(|tail| tail.starts_with('>') || tail.starts_with(char::is_whitespace))
}

pub(super) fn parse(raw: &str, mixed: Option<&roxmltree::Document<'_>>) -> Result<Vec<LyricLine>, ParseError> {
    // The parser merges alternative spellings and subtitle translations. Keep
    // replacement text out of the language picker before that distinction is lost.
    let mut rest = 0;
    let mut filtered = String::new();
    for node in mixed
        .into_iter()
        .flat_map(|doc| doc.descendants())
        .filter(|n| n.has_tag_name("translation") && n.attribute("type") == Some("replacement"))
    {
        let range = node.range();
        if range.start >= rest {
            filtered.push_str(&raw[rest..range.start]);
            rest = range.end;
        }
    }
    let input = if rest == 0 {
        raw
    } else {
        filtered.push_str(&raw[rest..]);
        &filtered
    };
    let document = ttml_processor::parse_ttml(input).map_err(|_| ParseError::Invalid("invalid music TTML"))?;
    let language = document.metadata.language.as_deref();
    // Preserve visible punctuation the parser omits between timed spans.
    let mut paragraphs = mixed
        .into_iter()
        .flat_map(|doc| doc.descendants().filter(|n| n.has_tag_name("p") && n.has_children()));
    let mut lines = Vec::with_capacity(document.lines.len());
    for line in document.lines {
        let original = paragraphs.next().filter(|node| {
            line.words.is_some()
                && node
                    .children()
                    .any(|c| c.is_text() && !c.text().unwrap_or_default().trim().is_empty())
        });
        let text = original
            .map(visible_text)
            .filter(|s| !s.is_empty())
            .unwrap_or(line.text);
        let start_ms = u64::from(line.start_time);
        let end_ms = u64::from(line.end_time);
        if !text.is_empty() {
            lines.push(LyricLine {
                start_ms,
                end_ms: (end_ms > start_ms).then_some(end_ms),
                cues: cues(&text, line.words.as_deref()),
                variants: variants(line.translations, line.romanizations),
                agent: line.agent_id.map(|s| s.to_string()),
                language: language.map(str::to_owned),
                text,
                ..Default::default()
            });
        }
        if let Some(bg) = line.background_vocal.filter(|b| !b.text.is_empty()) {
            let parent_ms = start_ms;
            let (start_ms, end_ms) = if bg.end_time > bg.start_time {
                (u64::from(bg.start_time), u64::from(bg.end_time))
            } else {
                (start_ms, end_ms)
            };
            lines.push(LyricLine {
                start_ms,
                end_ms: (end_ms > start_ms).then_some(end_ms),
                background_of_ms: Some(parent_ms),
                language: language.map(str::to_owned),
                cues: cues(&bg.text, bg.words.as_deref()),
                variants: variants(bg.translations, bg.romanizations),
                text: bg.text,
                ..Default::default()
            });
        }
    }
    lines.sort_by_key(|l| (l.start_ms, l.background_of_ms.is_some()));
    Ok(lines)
}

fn cues(text: &str, words: Option<&[Syllable]>) -> Vec<LyricCue> {
    let Some(words) = words else { return Vec::new() };
    let mut cursor = 0;
    let mut result = Vec::with_capacity(words.len());
    for word in words.iter().filter(|word| !word.text.is_empty()) {
        let Some(index) = text[cursor..].find(word.text.as_str()) else {
            return Vec::new();
        };
        let start = cursor + index;
        cursor = start + word.text.len();
        result.push(LyricCue {
            start_ms: word.start_time.into(),
            end_ms: (word.end_time > word.start_time).then_some(word.end_time.into()),
            byte_start: start as u32,
            byte_end: cursor as u32,
        });
    }
    result
}

fn variants(translations: Option<Vec<SubLyricContent>>, readings: Option<Vec<SubLyricContent>>) -> Vec<LyricVariant> {
    let mut result: Vec<LyricVariant> = Vec::new();
    for (role, items) in [
        (LyricRole::Translation, translations),
        (LyricRole::Pronunciation, readings),
    ] {
        for item in items.unwrap_or_default().into_iter().filter(|i| !i.text.is_empty()) {
            let language = item.language.as_deref().unwrap_or("und").to_owned();
            let cues = cues(&item.text, item.words.as_deref());
            if let Some(entry) = result
                .iter_mut()
                .find(|v| v.role == role && v.language.eq_ignore_ascii_case(&language) && v.text == item.text)
            {
                if entry.cues.is_empty() {
                    entry.cues = cues;
                }
            } else {
                result.push(LyricVariant {
                    role,
                    language,
                    start_ms: None,
                    end_ms: None,
                    text: item.text,
                    cues,
                });
            }
        }
    }
    result
}

fn visible_text(node: roxmltree::Node<'_, '_>) -> String {
    let mut text = String::new();
    for child in node.children() {
        if child.is_text() {
            text.push_str(child.text().unwrap_or_default());
        } else if child.is_element()
            && !child
                .attributes()
                .any(|attr| attr.name() == "role" && matches!(attr.value(), "x-translation" | "x-roman" | "x-bg"))
        {
            text.extend(child.descendants().filter(|n| n.is_text()).filter_map(|n| n.text()));
        }
    }
    text.trim().to_owned()
}

pub(super) fn plain_text(doc: &roxmltree::Document<'_>) -> Option<String> {
    let lines = doc
        .descendants()
        .filter(|n| n.has_tag_name("p"))
        .map(visible_text)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>();
    (!lines.is_empty()).then(|| lines.join("\n"))
}
