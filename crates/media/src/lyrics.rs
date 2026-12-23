use lianyin_share::structs::lyrics::{
    LyricCue, LyricLine, LyricRole, LyricVariant, LyricsFormat, LyricsParseStatus, LyricsSource, LyricsStatus,
    reduce_lyric_detail,
};

pub(crate) mod embedded;
mod selection;
mod ttml;

pub use selection::select_lyrics;

pub const SIDECAR_LYRICS: &[(&str, LyricsSource)] = &[
    ("lrc", LyricsSource::SidecarLrc),
    ("vtt", LyricsSource::SidecarVtt),
    ("elrc", LyricsSource::SidecarLrc),
    ("ttml", LyricsSource::SidecarTtml),
];

pub fn is_lyrics_extension(extension: &str) -> bool {
    SIDECAR_LYRICS
        .iter()
        .any(|(ext, _)| ext.eq_ignore_ascii_case(extension))
}

pub const MAX_LYRICS_BODY_BYTES: usize = 256 * 1024;
pub const MAX_TIMED_LYRIC_LINES: usize = 5_000;
const UNSUPPORTED_SENTINEL_HASH_INPUT: &str = "__LIANYIN_LYRICS_UNSUPPORTED_SENTINEL__";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LyricsCandidateContent<'a> {
    Bytes(&'a [u8]),
    Text(&'a str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LyricsCandidate<'a> {
    pub content: LyricsCandidateContent<'a>,
    pub source: LyricsSource,
    pub path_extension: Option<&'a str>,
    pub embedded_hint: Option<LyricsFormat>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedLyrics {
    pub status: LyricsStatus,
    pub format: LyricsFormat,
    pub source: LyricsSource,
    pub parse_status: LyricsParseStatus,
    pub content_hash: String,
    pub raw_text: String,
    pub raw_size: usize,
    pub lines: Vec<LyricLine>,
    pub plain_text: String,
    pub last_error: Option<String>,
}

impl ParsedLyrics {
    pub fn from_text(source: LyricsSource, text: &str) -> Self {
        Self::from_text_with_hint(source, text, None)
    }

    pub fn from_text_with_hint(source: LyricsSource, text: &str, format: Option<LyricsFormat>) -> Self {
        parse_lyrics_candidate(LyricsCandidate {
            content: LyricsCandidateContent::Text(text),
            source,
            path_extension: None,
            embedded_hint: format,
        })
    }

    /// Keep the lines for selection and serialize the exact document that will
    /// be read back. No JSON round trip is needed during metadata extraction.
    pub fn from_lines(source: LyricsSource, mut lines: Vec<LyricLine>) -> Self {
        if lines.is_empty() {
            return Self::from_text(source, "");
        }
        let format = LyricsFormat::Structured;
        if lines.len() <= MAX_TIMED_LYRIC_LINES {
            loop {
                let Ok(raw_text) = serde_json::to_string(&lines) else {
                    return unsupported_result(source, format, LyricsParseStatus::Unsupported);
                };
                if raw_text.len() <= MAX_LYRICS_BODY_BYTES {
                    return Self::synced(source, format, raw_text, lines);
                }
                if !reduce_lyric_detail(&mut lines) {
                    break;
                }
            }
        }
        unsupported_result(source, format, LyricsParseStatus::TooLarge)
    }

    fn synced(source: LyricsSource, format: LyricsFormat, raw_text: String, lines: Vec<LyricLine>) -> Self {
        Self {
            status: LyricsStatus::Synced,
            format,
            source,
            parse_status: LyricsParseStatus::Ok,
            content_hash: compute_content_hash(&raw_text),
            raw_size: raw_text.len(),
            raw_text,
            lines,
            plain_text: String::new(),
            last_error: None,
        }
    }
}

/// Link an explicitly labelled track after its source has matched the parent line.
pub fn attach_variant(target: &mut LyricLine, role: LyricRole, other: LyricLine) -> bool {
    if matches!(other.text.trim(), "" | "//") || other.text == target.text {
        return false;
    }
    let language = other.language.unwrap_or_else(|| "und".into());
    if target
        .variants
        .iter()
        .any(|v| v.role == role && v.language.eq_ignore_ascii_case(&language) && v.text == other.text)
    {
        return false;
    }
    if target.translation.as_ref() == Some(&other.text) {
        target.translation = None;
    }
    target.variants.push(LyricVariant {
        role,
        language,
        start_ms: Some(other.start_ms),
        end_ms: other.end_ms,
        text: other.text,
        cues: other.cues,
    });
    true
}

pub fn parse_lyrics_candidate(candidate: LyricsCandidate<'_>) -> ParsedLyrics {
    let fallback_format = detect_format_from_metadata(candidate.path_extension, candidate.embedded_hint);
    let normalized = match decode_candidate_content(candidate.content) {
        Ok(normalized) => normalized,
        Err(parse_status) => {
            return unsupported_result(candidate.source, fallback_format, parse_status);
        }
    };

    let xml = normalized
        .trim_start()
        .starts_with('<')
        .then(|| roxmltree::Document::parse(&normalized).ok())
        .flatten();
    let detected = detect_format(
        &normalized,
        candidate.path_extension,
        candidate.embedded_hint,
        xml.as_ref(),
    );
    let raw_size = normalized.len();

    match detected {
        DetectedFormat::Empty => ParsedLyrics {
            status: LyricsStatus::Empty,
            format: LyricsFormat::Unknown,
            source: candidate.source,
            parse_status: LyricsParseStatus::Empty,
            content_hash: String::new(),
            raw_text: String::new(),
            raw_size: 0,
            lines: Vec::new(),
            plain_text: String::new(),
            last_error: None,
        },
        DetectedFormat::Format(LyricsFormat::Plain) => ParsedLyrics {
            status: LyricsStatus::Plain,
            format: LyricsFormat::Plain,
            source: candidate.source,
            parse_status: LyricsParseStatus::Ok,
            content_hash: compute_content_hash(&normalized),
            raw_text: normalized.clone(),
            raw_size,
            lines: Vec::new(),
            plain_text: normalized,
            last_error: None,
        },
        DetectedFormat::Format(
            format @ (LyricsFormat::Lrc | LyricsFormat::Vtt | LyricsFormat::Structured | LyricsFormat::Ttml),
        ) => {
            let parsed = match format {
                LyricsFormat::Ttml => ttml::parse(&normalized, xml.as_ref()),
                LyricsFormat::Structured => serde_json::from_str::<Vec<LyricLine>>(&normalized)
                    .map_err(|_| ParseError::Invalid("invalid structured lyrics")),
                LyricsFormat::Vtt => parse_vtt_body(&normalized),
                _ => parse_lrc_body(&normalized),
            };
            match parsed {
                Ok(lines) if lines.len() > MAX_TIMED_LYRIC_LINES => unsupported_result_with_message(
                    candidate.source,
                    format,
                    LyricsParseStatus::TooLarge,
                    "timed lyrics exceed 5000 lines",
                ),
                Ok(lines) if !lines.is_empty() => ParsedLyrics::synced(candidate.source, format, normalized, lines),
                Err(ParseError::TooLarge(message)) => {
                    unsupported_result_with_message(candidate.source, format, LyricsParseStatus::TooLarge, message)
                }
                _ if format == LyricsFormat::Ttml => {
                    if let Some(text) = xml.as_ref().and_then(ttml::plain_text) {
                        ParsedLyrics {
                            status: LyricsStatus::Plain,
                            format: LyricsFormat::Plain,
                            source: candidate.source,
                            parse_status: LyricsParseStatus::Ok,
                            content_hash: compute_content_hash(&text),
                            raw_size: text.len(),
                            raw_text: text.clone(),
                            lines: Vec::new(),
                            plain_text: text,
                            last_error: None,
                        }
                    } else {
                        unsupported_result(candidate.source, format, LyricsParseStatus::Unsupported)
                    }
                }
                _ if format == LyricsFormat::Structured => {
                    unsupported_result(candidate.source, format, LyricsParseStatus::Unsupported)
                }
                result => ParsedLyrics {
                    status: LyricsStatus::ParseFailed,
                    format,
                    source: candidate.source,
                    parse_status: LyricsParseStatus::Invalid,
                    content_hash: compute_content_hash(&normalized),
                    raw_text: normalized,
                    raw_size,
                    lines: Vec::new(),
                    plain_text: String::new(),
                    last_error: Some(
                        match result {
                            Err(ParseError::Invalid(message)) => message,
                            _ => "no timed lines",
                        }
                        .into(),
                    ),
                },
            }
        }
        DetectedFormat::Format(LyricsFormat::Unknown) => ParsedLyrics {
            status: LyricsStatus::Unsupported,
            format: LyricsFormat::Unknown,
            source: candidate.source,
            parse_status: LyricsParseStatus::Unsupported,
            content_hash: compute_content_hash(&normalized),
            raw_text: normalized,
            raw_size,
            lines: Vec::new(),
            plain_text: String::new(),
            last_error: Some("unsupported lyrics format".to_string()),
        },
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DetectedFormat {
    Empty,
    Format(LyricsFormat),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParseError {
    Invalid(&'static str),
    TooLarge(&'static str),
}

fn unsupported_result(source: LyricsSource, format: LyricsFormat, parse_status: LyricsParseStatus) -> ParsedLyrics {
    let last_error = match parse_status {
        LyricsParseStatus::TooLarge => Some("lyrics body exceeds size or line limits".to_string()),
        LyricsParseStatus::DecodeFailed => Some("lyrics body is not valid UTF-8".to_string()),
        LyricsParseStatus::Unsupported => Some("unsupported lyrics format".to_string()),
        _ => None,
    };

    ParsedLyrics {
        status: LyricsStatus::Unsupported,
        format,
        source,
        parse_status,
        content_hash: unsupported_sentinel_hash(),
        raw_text: String::new(),
        raw_size: 0,
        lines: Vec::new(),
        plain_text: String::new(),
        last_error,
    }
}

fn unsupported_result_with_message(
    source: LyricsSource,
    format: LyricsFormat,
    parse_status: LyricsParseStatus,
    message: &'static str,
) -> ParsedLyrics {
    let mut result = unsupported_result(source, format, parse_status);
    result.last_error = Some(message.to_string());
    result
}

fn decode_candidate_content(content: LyricsCandidateContent<'_>) -> Result<String, LyricsParseStatus> {
    match content {
        LyricsCandidateContent::Bytes(bytes) => {
            if bytes.len() > MAX_LYRICS_BODY_BYTES {
                return Err(LyricsParseStatus::TooLarge);
            }

            let decoded = std::str::from_utf8(bytes).map_err(|_| LyricsParseStatus::DecodeFailed)?;
            normalize_and_limit(decoded)
        }
        LyricsCandidateContent::Text(text) => {
            if text.len() > MAX_LYRICS_BODY_BYTES {
                return Err(LyricsParseStatus::TooLarge);
            }

            normalize_and_limit(text)
        }
    }
}

fn normalize_and_limit(text: &str) -> Result<String, LyricsParseStatus> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    if normalized.len() > MAX_LYRICS_BODY_BYTES {
        return Err(LyricsParseStatus::TooLarge);
    }

    Ok(normalized)
}

fn detect_format(
    normalized: &str,
    path_extension: Option<&str>,
    embedded_hint: Option<LyricsFormat>,
    xml: Option<&roxmltree::Document<'_>>,
) -> DetectedFormat {
    let declared = detect_format_from_metadata(path_extension, embedded_hint);
    if declared == LyricsFormat::Structured {
        return DetectedFormat::Format(declared);
    }
    if declared == LyricsFormat::Ttml || ttml::is_document(normalized, xml) {
        return DetectedFormat::Format(LyricsFormat::Ttml);
    }
    if declared == LyricsFormat::Lrc && path_extension.is_some() {
        return DetectedFormat::Format(LyricsFormat::Lrc);
    }
    if matches_extension(path_extension, "vtt") || normalized.starts_with("WEBVTT") {
        return DetectedFormat::Format(LyricsFormat::Vtt);
    }
    if contains_lrc_timestamp(normalized) {
        return DetectedFormat::Format(LyricsFormat::Lrc);
    }
    if normalized.trim().is_empty() {
        return DetectedFormat::Empty;
    }
    if let Some(format) = embedded_hint.filter(|format| !matches!(format, LyricsFormat::Unknown)) {
        return DetectedFormat::Format(format);
    }

    DetectedFormat::Format(LyricsFormat::Plain)
}

fn detect_format_from_metadata(path_extension: Option<&str>, embedded_hint: Option<LyricsFormat>) -> LyricsFormat {
    if matches_extension(path_extension, "lrc") || matches_extension(path_extension, "elrc") {
        LyricsFormat::Lrc
    } else if matches_extension(path_extension, "ttml") {
        LyricsFormat::Ttml
    } else if matches_extension(path_extension, "vtt") {
        LyricsFormat::Vtt
    } else {
        embedded_hint.unwrap_or(LyricsFormat::Unknown)
    }
}

fn matches_extension(path_extension: Option<&str>, expected: &str) -> bool {
    path_extension.is_some_and(|extension| extension.eq_ignore_ascii_case(expected))
}

fn contains_lrc_timestamp(normalized: &str) -> bool {
    normalized
        .lines()
        .any(|line| !extract_lrc_timestamps(line).0.is_empty())
}

fn parse_lrc_body(body: &str) -> Result<Vec<LyricLine>, ParseError> {
    // Multiple line tags can multiply a short input. Allow every cue that could
    // fit in one unexpanded file, then keep just the repeated line timing.
    let mut remaining_text = MAX_LYRICS_BODY_BYTES;
    let mut remaining_cues = MAX_LYRICS_BODY_BYTES / "<0:0>x".len();
    let mut offset = 0;
    let mut lines = Vec::new();
    for line in body.lines() {
        if let Some(next) = parse_lrc_offset(line) {
            offset = next;
            continue;
        }
        let (timestamps, remainder) = extract_lrc_timestamps(line);
        let Some(&origin) = timestamps.first() else { continue };
        let (text, cues) = lrc_text_and_cues(remainder);
        if text.is_empty() {
            continue;
        }
        // Each final line can also carry one same-time companion.
        if lines.len() + timestamps.len() > MAX_TIMED_LYRIC_LINES * 2 {
            return Err(ParseError::TooLarge("too many repeated lyric lines"));
        }
        remaining_text = remaining_text
            .checked_sub(text.len().saturating_mul(timestamps.len()))
            .ok_or(ParseError::TooLarge("expanded lyrics exceed the text limit"))?;
        let cues = if let Some(left) = remaining_cues.checked_sub(cues.len().saturating_mul(timestamps.len())) {
            remaining_cues = left;
            cues
        } else {
            Vec::new()
        };
        // Repeated line tags share one set of inline timings relative to the first verse.
        for timestamp in timestamps {
            let shifted = |time: u64| {
                (i128::from(time) + i128::from(timestamp) - i128::from(origin) - i128::from(offset))
                    .clamp(0, u64::MAX as i128) as u64
            };
            let mut cues = cues.clone();
            for cue in &mut cues {
                cue.start_ms = shifted(cue.start_ms);
                cue.end_ms = cue.end_ms.map(shifted);
            }
            lines.push(LyricLine {
                start_ms: shifted(origin),
                end_ms: cues.last().and_then(|cue| cue.end_ms),
                text: text.clone(),
                cues,
                ..Default::default()
            });
        }
    }
    if lines.is_empty() {
        return Err(ParseError::Invalid("no valid LRC timestamps found"));
    }
    lines.sort_by_key(|line| line.start_ms);
    let mut paired = Vec::with_capacity(lines.len());
    let mut lines = lines.into_iter().peekable();
    while let Some(mut line) = lines.next() {
        if let Some(companion) = lines.next_if(|next| next.start_ms == line.start_ms && next.cues.is_empty()) {
            line.translation = Some(companion.text);
        }
        let start = line.start_ms;
        paired.push(line);
        while let Some(other) = lines.next_if(|next| next.start_ms == start) {
            paired.push(other);
        }
    }
    Ok(paired)
}

fn parse_lrc_offset(line: &str) -> Option<i64> {
    let trimmed = line.trim();
    let inner = trimmed.strip_prefix('[')?.strip_suffix(']')?;
    let (name, value) = inner.split_once(':')?;
    if !name.eq_ignore_ascii_case("offset") {
        return None;
    }

    value.trim().parse::<i64>().ok()
}

fn extract_lrc_timestamps(line: &str) -> (Vec<u64>, &str) {
    let mut remaining = line;
    let mut timestamps = Vec::new();

    while let Some(rest) = remaining.strip_prefix('[') {
        let Some(end_index) = rest.find(']') else {
            break;
        };
        let inner = &rest[..end_index];
        let Some(timestamp) = parse_lrc_timestamp(inner) else {
            break;
        };
        timestamps.push(timestamp);
        remaining = &rest[end_index + 1..];
    }

    (timestamps, remaining)
}

fn parse_lrc_timestamp(value: &str) -> Option<u64> {
    let (minutes, seconds_part) = value.split_once(':')?;
    let minutes = minutes.parse::<u64>().ok()?;
    let (seconds, fraction_ms) = if let Some((seconds, fraction)) = seconds_part.split_once('.') {
        let seconds = seconds.parse::<u64>().ok()?;
        let fraction_ms = match fraction.len() {
            2 => fraction.parse::<u64>().ok()?.checked_mul(10)?,
            3 => fraction.parse::<u64>().ok()?,
            _ => return None,
        };
        (seconds, fraction_ms)
    } else {
        (seconds_part.parse::<u64>().ok()?, 0)
    };

    if seconds >= 60 || fraction_ms >= 1_000 {
        return None;
    }

    Some(
        minutes
            .checked_mul(60_000)?
            .checked_add(seconds.checked_mul(1_000)?)?
            .checked_add(fraction_ms)?,
    )
}

fn lrc_text_and_cues(mut rest: &str) -> (String, Vec<LyricCue>) {
    let mut text = String::with_capacity(rest.len());
    let mut marks = Vec::new();
    while let Some((before, tag)) = rest.split_once('<') {
        text.push_str(before);
        if let Some(end) = tag.find(['<', '>'])
            && tag.as_bytes()[end] == b'>'
            && let Some(start) = parse_lrc_timestamp(&tag[..end])
        {
            marks.push((start, text.len()));
            rest = &tag[end + 1..];
        } else {
            text.push('<');
            rest = tag;
        }
    }
    text.push_str(rest);
    timed_text(&text, &marks)
}

fn timed_text(text: &str, marks: &[(u64, usize)]) -> (String, Vec<LyricCue>) {
    let leading = text.len() - text.trim_start().len();
    let text = text.trim();
    let offset = |pos: usize| pos.saturating_sub(leading).min(text.len()) as u32;
    let mut cues = Vec::with_capacity(marks.len());
    for (i, &(start_ms, start)) in marks.iter().enumerate() {
        let next = marks.get(i + 1);
        let byte_start = offset(start);
        let byte_end = next.map_or(text.len() as u32, |&(_, pos)| offset(pos));
        if byte_start < byte_end {
            cues.push(LyricCue {
                start_ms,
                end_ms: next.map(|&(time, _)| time).filter(|&time| time > start_ms),
                byte_start,
                byte_end,
            });
        }
    }
    (text.to_owned(), cues)
}

fn parse_vtt_body(body: &str) -> Result<Vec<LyricLine>, ParseError> {
    let lines: Vec<&str> = body.lines().collect();
    let mut parsed_lines = Vec::new();
    let mut index = 0;

    while index < lines.len() {
        while index < lines.len() && lines[index].trim().is_empty() {
            index += 1;
        }
        if index >= lines.len() {
            break;
        }

        let block_start = index;
        while index < lines.len() && !lines[index].trim().is_empty() {
            index += 1;
        }
        let block = &lines[block_start..index];
        if block.is_empty() {
            continue;
        }

        let first = block[0].trim();
        if first.starts_with("WEBVTT") || is_vtt_skip_block(first) {
            continue;
        }

        if let Some(line) = parse_vtt_cue_block(block)? {
            parsed_lines.push(line);
            if parsed_lines.len() > MAX_TIMED_LYRIC_LINES {
                return Err(ParseError::TooLarge("timed lyrics exceed 5000 lines"));
            }
        }
    }

    if parsed_lines.is_empty() {
        return Err(ParseError::Invalid("no valid VTT cues found"));
    }

    Ok(parsed_lines)
}

fn is_vtt_skip_block(line: &str) -> bool {
    line.starts_with("NOTE") || line == "STYLE" || line == "REGION"
}

fn parse_vtt_cue_block(block: &[&str]) -> Result<Option<LyricLine>, ParseError> {
    let timing_index = if block[0].contains("-->") {
        0
    } else if block.len() >= 2 && block[1].contains("-->") {
        1
    } else {
        return Ok(None);
    };

    let Some((start_ms, end_ms)) = parse_vtt_timing_line(block[timing_index].trim()) else {
        return Err(ParseError::Invalid("invalid VTT cue timing"));
    };

    let text_lines: Vec<String> = block[timing_index + 1..]
        .iter()
        .map(|line| line.trim())
        .filter(|line| !line.is_empty())
        .map(ToOwned::to_owned)
        .collect();

    if text_lines.is_empty() {
        return Ok(None);
    }

    let (text, translation) = if text_lines.len() == 2 {
        (text_lines[0].clone(), Some(text_lines[1].clone()))
    } else if text_lines.len() >= 3 {
        (text_lines.join("\n"), None)
    } else {
        (text_lines[0].clone(), None)
    };

    Ok(Some(LyricLine {
        start_ms,
        end_ms: Some(end_ms),
        text,
        translation,
        ..Default::default()
    }))
}

fn parse_vtt_timing_line(line: &str) -> Option<(u64, u64)> {
    let (start, end_with_settings) = line.split_once("-->")?;
    let start_ms = parse_vtt_timestamp(start.trim())?;
    let end_text = end_with_settings.split_whitespace().next()?;
    let end_ms = parse_vtt_timestamp(end_text.trim())?;
    Some((start_ms, end_ms))
}

fn parse_vtt_timestamp(value: &str) -> Option<u64> {
    let parts: Vec<&str> = value.split(':').collect();
    let (hours, minutes, seconds_part) = match parts.as_slice() {
        [minutes, seconds_part] => (0_u64, minutes.parse::<u64>().ok()?, *seconds_part),
        [hours, minutes, seconds_part] => (hours.parse::<u64>().ok()?, minutes.parse::<u64>().ok()?, *seconds_part),
        _ => return None,
    };
    let (seconds, fraction) = seconds_part.split_once('.')?;
    let seconds = seconds.parse::<u64>().ok()?;
    if minutes >= 60 || seconds >= 60 {
        return None;
    }

    let fraction_ms = match fraction.len() {
        2 => fraction.parse::<u64>().ok()?.checked_mul(10)?,
        3 => fraction.parse::<u64>().ok()?,
        _ => return None,
    };
    if fraction_ms >= 1_000 {
        return None;
    }

    Some(
        hours
            .checked_mul(3_600_000)?
            .checked_add(minutes.checked_mul(60_000)?)?
            .checked_add(seconds.checked_mul(1_000)?)?
            .checked_add(fraction_ms)?,
    )
}

fn compute_content_hash(text: &str) -> String {
    format!("{:X}", md5::compute(text.as_bytes()))
}

fn unsupported_sentinel_hash() -> String {
    compute_content_hash(UNSUPPORTED_SENTINEL_HASH_INPUT)
}

#[cfg(test)]
mod tests {
    use super::{
        LyricsCandidate, LyricsCandidateContent, MAX_LYRICS_BODY_BYTES, MAX_TIMED_LYRIC_LINES, parse_lyrics_candidate,
    };
    use lianyin_share::structs::lyrics::{LyricsFormat, LyricsParseStatus, LyricsSource, LyricsStatus};

    fn parse_text(text: &str, path_extension: Option<&str>) -> super::ParsedLyrics {
        parse_lyrics_candidate(LyricsCandidate {
            content: LyricsCandidateContent::Text(text),
            source: LyricsSource::Embedded,
            path_extension,
            embedded_hint: None,
        })
    }

    fn parse_bytes(bytes: &[u8], path_extension: Option<&str>) -> super::ParsedLyrics {
        parse_lyrics_candidate(LyricsCandidate {
            content: LyricsCandidateContent::Bytes(bytes),
            source: LyricsSource::SidecarLrc,
            path_extension,
            embedded_hint: None,
        })
    }

    #[test]
    fn lyrics_lrc_supports_timestamp_variants_and_multi_timestamp_expansion() {
        let parsed = parse_text("[00:01]one\n[00:02.34]two\n[00:03.456][00:04.456]three", Some("lrc"));

        assert_eq!(parsed.status, LyricsStatus::Synced);
        assert_eq!(parsed.format, LyricsFormat::Lrc);
        assert_eq!(parsed.parse_status, LyricsParseStatus::Ok);
        assert_eq!(parsed.lines.len(), 4);
        assert_eq!(parsed.lines[0].start_ms, 1_000);
        assert_eq!(parsed.lines[0].text, "one");
        assert_eq!(parsed.lines[1].start_ms, 2_340);
        assert_eq!(parsed.lines[2].start_ms, 3_456);
        assert_eq!(parsed.lines[3].start_ms, 4_456);
        assert_eq!(parsed.lines[3].text, "three");
    }

    #[test]
    fn lyrics_lrc_applies_offset_and_saturates_at_zero() {
        let parsed = parse_text(
            "[offset:+1500]\n[00:01.000]first\n[offset:-250]\n[00:01.000]second",
            Some("lrc"),
        );

        assert_eq!(parsed.status, LyricsStatus::Synced);
        assert_eq!(parsed.lines.len(), 2);
        assert_eq!(parsed.lines[0].start_ms, 0);
        assert_eq!(parsed.lines[1].start_ms, 1_250);
    }

    #[test]
    fn lyrics_lrc_keeps_word_timing() {
        let parsed = parse_text("[00:01.00]<00:01.50>Hello <00:02.00>world", None);

        assert_eq!(parsed.status, LyricsStatus::Synced);
        assert_eq!(parsed.format, LyricsFormat::Lrc);
        assert_eq!(parsed.lines.len(), 1);
        assert_eq!(parsed.lines[0].text, "Hello world");
        assert_eq!(parsed.lines[0].translation, None);
        let parsed = parse_text(
            "[offset:+100]\n[00:01][00:04] <00:01.10>晚 <00:01.50>风<00:02> ",
            Some("elrc"),
        );
        let line = &parsed.lines[1];
        assert_eq!(line.text, "晚 风");
        let intervals: Vec<_> = line
            .cues
            .iter()
            .map(|cue| {
                (
                    cue.start_ms,
                    cue.end_ms,
                    &line.text[cue.byte_start as usize..cue.byte_end as usize],
                )
            })
            .collect();
        assert_eq!(intervals, [(4000, Some(4400), "晚 "), (4400, Some(4900), "风")]);
    }

    #[test]
    fn lyrics_ttml_keeps_repeated_words_duets_and_explicit_translations() {
        let raw = include_str!("../tests/fixtures/lyrics.ttml");
        let parsed = parse_text(raw, Some("ttml"));
        assert_eq!(parsed.status, LyricsStatus::Synced);
        let [first, harmony, repeated, long, untranslated] = &parsed.lines[..] else {
            panic!("expected four lines plus harmony")
        };
        assert_eq!(first.text, "hi hi！");
        assert_eq!(first.cues[1].byte_start, 3);
        assert_eq!(first.agent.as_deref(), Some("v1"));
        assert_eq!(first.variants.len(), 2);
        assert_eq!(first.variants[0].text, "初见");
        assert_eq!(
            first.variants[1].role,
            lianyin_share::structs::lyrics::LyricRole::Pronunciation
        );
        assert_eq!(repeated.variants[0].text, "又见");
        assert_eq!(long.variants.len(), 2);
        assert!(untranslated.variants.is_empty());
        assert_eq!(harmony.background_of_ms, Some(1_000));
        assert_eq!((harmony.start_ms, harmony.end_ms), (3000, Some(5000)));
        assert_eq!(parse_text(raw, None).lines, parsed.lines);
    }

    #[test]
    fn lyrics_lrc_limits_expansion_before_copying_repeated_timing() {
        let tags = "[00:00]".repeat(100);
        let repeated = format!("{tags}{}", "<00:01>x".repeat(500));
        let parsed = parse_text(&repeated, Some("lrc"));
        assert_eq!(parsed.status, LyricsStatus::Synced);
        assert!(
            parsed
                .lines
                .iter()
                .all(|line| line.text.len() == 500 && line.cues.is_empty())
        );
        let expanded = format!("{tags}{}", "a".repeat(3_000));
        assert_eq!(
            parse_text(&expanded, Some("lrc")).parse_status,
            LyricsParseStatus::TooLarge
        );
    }

    #[test]
    fn lyrics_ttml_skips_nested_replacement_annotations() {
        let sample = include_str!("../tests/fixtures/lyrics.ttml")
            .replace("沿著光", r#"<translation type="replacement">沿著光</translation>"#);
        let parsed = parse_text(&sample, None);
        assert_eq!(parsed.status, LyricsStatus::Synced);
        assert!(parsed.lines.last().unwrap().variants.is_empty());
    }

    #[test]
    fn lyrics_lrc_skips_empty_timestamp_lines_after_markup_strip() {
        let parsed = parse_text(
            "[00:00.50]\n[00:01.00]Hello\n[00:02.00]   \n[00:03.00]<00:03.50>\n[00:04.00]World",
            Some("lrc"),
        );

        assert_eq!(parsed.status, LyricsStatus::Synced);
        assert_eq!(parsed.format, LyricsFormat::Lrc);
        assert_eq!(parsed.lines.len(), 2);
        assert_eq!(parsed.lines[0].start_ms, 1_000);
        assert_eq!(parsed.lines[0].text, "Hello");
        assert_eq!(parsed.lines[1].start_ms, 4_000);
        assert_eq!(parsed.lines[1].text, "World");
    }

    #[test]
    fn lyrics_lrc_pairs_same_time_translation_and_keeps_third_line_standalone() {
        let parsed = parse_text(
            "[00:01.00]Hello\n[00:01.00]你好\n[00:02.00]A\n[00:02.00]甲\n[00:02.00]B",
            None,
        );

        assert_eq!(parsed.status, LyricsStatus::Synced);
        assert_eq!(parsed.lines.len(), 3);
        assert_eq!(parsed.lines[0].text, "Hello");
        assert_eq!(parsed.lines[0].translation.as_deref(), Some("你好"));
        assert_eq!(parsed.lines[1].start_ms, 2_000);
        assert_eq!(parsed.lines[1].text, "A");
        assert_eq!(parsed.lines[1].translation.as_deref(), Some("甲"));
        assert_eq!(parsed.lines[2].start_ms, 2_000);
        assert_eq!(parsed.lines[2].text, "B");
        assert_eq!(parsed.lines[2].translation, None);
    }

    #[test]
    fn lyrics_vtt_parses_webvtt_cues_and_translation_lines() {
        let parsed = parse_text("WEBVTT\n\n00:00:01.000 --> 00:00:02.500\nHello\n你好\n", Some("vtt"));

        assert_eq!(parsed.status, LyricsStatus::Synced);
        assert_eq!(parsed.format, LyricsFormat::Vtt);
        assert_eq!(parsed.parse_status, LyricsParseStatus::Ok);
        assert_eq!(parsed.lines.len(), 1);
        assert_eq!(parsed.lines[0].start_ms, 1_000);
        assert_eq!(parsed.lines[0].end_ms, Some(2_500));
        assert_eq!(parsed.lines[0].text, "Hello");
        assert_eq!(parsed.lines[0].translation.as_deref(), Some("你好"));
    }

    #[test]
    fn lyrics_vtt_skips_note_style_region_blocks_and_keeps_three_lines_conservative() {
        let parsed = parse_text(
            "WEBVTT\n\nNOTE details\nskip me\n\nSTYLE\n::cue { color: lime; }\n\nREGION\nid:top\n\ncue-1\n00:00:03.000 --> 00:00:04.000 align:start\nA\nB\nC\n",
            None,
        );

        assert_eq!(parsed.status, LyricsStatus::Synced);
        assert_eq!(parsed.format, LyricsFormat::Vtt);
        assert_eq!(parsed.lines.len(), 1);
        assert_eq!(parsed.lines[0].start_ms, 3_000);
        assert_eq!(parsed.lines[0].end_ms, Some(4_000));
        assert_eq!(parsed.lines[0].text, "A\nB\nC");
        assert_eq!(parsed.lines[0].translation, None);
    }

    #[test]
    fn lyrics_plain_and_empty_detection_follow_normalized_text() {
        let plain = parse_text("just words\nnext line", None);
        let empty = parse_text(" \r\n\t\r", None);

        assert_eq!(plain.status, LyricsStatus::Plain);
        assert_eq!(plain.format, LyricsFormat::Plain);
        assert_eq!(plain.parse_status, LyricsParseStatus::Ok);
        assert_eq!(plain.lines.len(), 0);
        assert_eq!(plain.plain_text, "just words\nnext line");

        assert_eq!(empty.status, LyricsStatus::Empty);
        assert_eq!(empty.format, LyricsFormat::Unknown);
        assert_eq!(empty.parse_status, LyricsParseStatus::Empty);
        assert!(empty.content_hash.is_empty());
        assert_eq!(empty.raw_text, "");
    }

    #[test]
    fn lyrics_decode_failure_and_size_limits_return_unsupported_without_raw_body() {
        let decode_failed = parse_bytes(&[0x80, 0x81, 0x82], Some("lrc"));
        let oversized_text = "x".repeat(MAX_LYRICS_BODY_BYTES + 1);
        let too_large = parse_text(&oversized_text, Some("txt"));

        assert_eq!(decode_failed.status, LyricsStatus::Unsupported);
        assert_eq!(decode_failed.parse_status, LyricsParseStatus::DecodeFailed);
        assert!(!decode_failed.content_hash.is_empty());
        assert!(decode_failed.raw_text.is_empty());

        assert_eq!(too_large.status, LyricsStatus::Unsupported);
        assert_eq!(too_large.parse_status, LyricsParseStatus::TooLarge);
        assert!(!too_large.content_hash.is_empty());
        assert!(too_large.raw_text.is_empty());
        assert!(too_large.lines.is_empty());
    }

    #[test]
    fn lyrics_timed_line_limit_returns_unsupported_without_raw_body() {
        let mut lrc = String::new();
        for index in 0..=MAX_TIMED_LYRIC_LINES {
            let seconds = index % 60;
            let minutes = index / 60;
            lrc.push_str(&format!("[{minutes:02}:{seconds:02}.00]line {index}\n"));
        }

        let parsed = parse_text(&lrc, Some("lrc"));

        assert_eq!(parsed.status, LyricsStatus::Unsupported);
        assert_eq!(parsed.parse_status, LyricsParseStatus::TooLarge);
        assert!(parsed.raw_text.is_empty());
        assert!(parsed.lines.is_empty());
    }

    #[test]
    fn lyrics_lrc_accepts_more_than_5000_expanded_seeds_when_final_paired_lines_fit_limit() {
        let mut lrc = String::new();
        for index in 0..MAX_TIMED_LYRIC_LINES {
            let minutes = index / 60;
            let seconds = index % 60;
            lrc.push_str(&format!("[{minutes:02}:{seconds:02}.00]line {index}\n"));
            lrc.push_str(&format!("[{minutes:02}:{seconds:02}.00]译文 {index}\n"));
        }

        let parsed = parse_text(&lrc, Some("lrc"));

        assert_eq!(parsed.status, LyricsStatus::Synced);
        assert_eq!(parsed.parse_status, LyricsParseStatus::Ok);
        assert_eq!(parsed.lines.len(), MAX_TIMED_LYRIC_LINES);
        assert_eq!(parsed.lines[0].translation.as_deref(), Some("译文 0"));
        assert_eq!(
            parsed.lines.last().and_then(|line| line.translation.as_deref()),
            Some("译文 4999")
        );
    }

    #[test]
    fn lyrics_hash_ignores_utf8_bom_and_normalizes_newlines() {
        let bytes = b"\xEF\xBB\xBFplain\r\nlyrics\r";
        let from_bytes = parse_bytes(bytes, None);
        let from_text = parse_text("plain\nlyrics\n", None);

        assert_eq!(from_bytes.status, LyricsStatus::Plain);
        assert_eq!(from_text.status, LyricsStatus::Plain);
        assert_eq!(from_bytes.raw_text, "plain\nlyrics\n");
        assert_eq!(from_text.raw_text, "plain\nlyrics\n");
        assert_eq!(from_bytes.content_hash, from_text.content_hash);
    }
}
