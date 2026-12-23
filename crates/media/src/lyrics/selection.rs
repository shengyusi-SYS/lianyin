use super::ParsedLyrics;
use lianyin_share::structs::lyrics::{LyricLine, LyricRole, LyricsStatus};

// A centisecond time may be truncated from a millisecond clock. Ties and
// simultaneous voices are ambiguous, so never use row order to resolve them.
pub(super) fn matching_line(lines: &[LyricLine], at: u64) -> Option<usize> {
    const PRECISION_MS: u64 = 10;
    let next = lines.partition_point(|line| line.start_ms < at);
    let distance = |i: usize| lines[i].start_ms.abs_diff(at);
    let nearest = (next.saturating_sub(1)..(next + 1).min(lines.len())).min_by_key(|&i| distance(i))?;
    let gap = distance(nearest);
    if gap > PRECISION_MS
        || (nearest > 0 && distance(nearest - 1) == gap)
        || (nearest + 1 < lines.len() && distance(nearest + 1) == gap)
    {
        return None;
    }
    Some(nearest)
}

// A shorter edition is only an excerpt when every line belongs to the
// longer one. Counting lines alone would reward unrelated translations.
pub(super) fn excerpt(short: &[LyricLine], full: &[LyricLine]) -> bool {
    if short.is_empty() || short.len() >= full.len() {
        return false;
    }
    let mut remaining = full;
    for line in short {
        let Some(i) = matching_line(remaining, line.start_ms) else {
            return false;
        };
        if remaining[i].text != line.text {
            return false;
        }
        remaining = &remaining[i + 1..];
    }
    true
}

/// Select one whole document, retaining its caller-owned source information.
pub fn select_lyrics<T>(mut candidates: Vec<T>, document: impl Fn(&T) -> &ParsedLyrics) -> Option<T> {
    let winner = candidates
        .iter()
        .enumerate()
        .filter_map(|(index, item)| {
            let lyrics = document(item);
            let status = match lyrics.status {
                LyricsStatus::Synced => 3,
                LyricsStatus::Plain => 2,
                LyricsStatus::ParseFailed => 1,
                LyricsStatus::Unsupported => 0,
                _ => return None,
            };
            let complete = !candidates
                .iter()
                .any(|other| excerpt(&lyrics.lines, &document(other).lines));
            let timed = lyrics.lines.iter().any(|l| !l.cues.is_empty());
            let translated = lyrics
                .lines
                .iter()
                .any(|l| l.variants.iter().any(|v| v.role == LyricRole::Translation));
            Some(((status, complete, timed, translated, std::cmp::Reverse(index)), index))
        })
        .max()?
        .1;
    Some(candidates.swap_remove(winner))
}
