//! 按 Unicode Script 将输入切段。
//!
//! 规则（与 spec §5 / §10 对齐）：
//! - 空白符（`char::is_whitespace`）作段边界，不入任何段；
//! - `Script::Common` / `Script::Inherited`（数字、标点、常用符号）并入左邻段；若左邻为空则暂挂，
//!   随后第一个实字符决定段的 script；没有其它文字但含数字的段保留为 Common；
//! - 不同非 Common script 之间强制切段。

use unicode_script::{Script, UnicodeScript};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment<'a> {
    pub script: Script,
    pub text: &'a str,
}

/// 切分输入为若干 `Segment`。纯空白／符号为空，独立数字也是有效段。
pub fn segment_by_script(input: &str) -> Vec<Segment<'_>> {
    let mut out: Vec<Segment<'_>> = Vec::new();

    // 当前段状态：起点 / 终点 byte offset；script=None 表示尚未遇到实字符。
    let mut start: Option<usize> = None;
    let mut end: usize = 0;
    let mut script: Option<Script> = None;

    for (i, ch) in input.char_indices() {
        let ch_end = i + ch.len_utf8();

        if ch.is_whitespace() {
            if let Some(s) = start.take() {
                commit(&mut out, input, s, end, script.take());
            }
            continue;
        }

        let ch_script = ch.script();
        let is_common = matches!(ch_script, Script::Common | Script::Inherited);

        match (start, script) {
            (None, _) => {
                start = Some(i);
                end = ch_end;
                script = if is_common { None } else { Some(ch_script) };
            }
            (Some(_), None) => {
                end = ch_end;
                if !is_common {
                    script = Some(ch_script);
                }
            }
            (Some(s), Some(prev)) => {
                if is_common || ch_script == prev {
                    end = ch_end;
                } else {
                    commit(&mut out, input, s, end, Some(prev));
                    start = Some(i);
                    end = ch_end;
                    script = Some(ch_script);
                }
            }
        }
    }

    if let Some(s) = start {
        commit(&mut out, input, s, end, script);
    }

    out
}

fn commit<'a>(out: &mut Vec<Segment<'a>>, input: &'a str, start: usize, end: usize, script: Option<Script>) {
    let Some(script) = script.or_else(|| {
        input[start..end]
            .chars()
            .any(char::is_numeric)
            .then_some(Script::Common)
    }) else {
        return;
    };
    if start < end {
        out.push(Segment {
            script,
            text: &input[start..end],
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seg(s: Script, t: &str) -> Segment<'_> {
        Segment { script: s, text: t }
    }

    #[test]
    fn empty() {
        assert!(segment_by_script("").is_empty());
    }

    #[test]
    fn all_whitespace() {
        assert!(segment_by_script("   \t\n ").is_empty());
    }

    #[test]
    fn all_common_punctuation() {
        assert!(segment_by_script("!!!,.-").is_empty());
    }

    #[test]
    fn all_emoji() {
        assert!(segment_by_script("🎵🎶").is_empty());
    }

    #[test]
    fn pure_han() {
        assert_eq!(segment_by_script("周杰伦"), vec![seg(Script::Han, "周杰伦")]);
    }

    #[test]
    fn pure_latin() {
        assert_eq!(segment_by_script("beyonce"), vec![seg(Script::Latin, "beyonce")]);
    }

    #[test]
    fn han_latin_no_space() {
        assert_eq!(
            segment_by_script("周zjl"),
            vec![seg(Script::Han, "周"), seg(Script::Latin, "zjl")]
        );
    }

    #[test]
    fn whitespace_as_boundary() {
        assert_eq!(
            segment_by_script("周 七"),
            vec![seg(Script::Han, "周"), seg(Script::Han, "七")]
        );
    }

    #[test]
    fn hiragana_katakana_split() {
        let segs = segment_by_script("宇多田ヒカル");
        assert_eq!(segs, vec![seg(Script::Han, "宇多田"), seg(Script::Katakana, "ヒカル")]);
    }

    #[test]
    fn hangul() {
        assert_eq!(segment_by_script("방탄소년단"), vec![seg(Script::Hangul, "방탄소년단")]);
    }

    #[test]
    fn common_attaches_to_left_latin() {
        let segs = segment_by_script("abc123");
        assert_eq!(segs, vec![seg(Script::Latin, "abc123")]);
    }

    #[test]
    fn common_leading_then_latin() {
        let segs = segment_by_script("...abc");
        assert_eq!(segs, vec![seg(Script::Latin, "...abc")]);
    }

    #[test]
    fn common_between_latin() {
        let segs = segment_by_script("abc,def");
        assert_eq!(segs, vec![seg(Script::Latin, "abc,def")]);
    }

    #[test]
    fn diacritics_latin() {
        let segs = segment_by_script("Beyoncé");
        assert_eq!(segs, vec![seg(Script::Latin, "Beyoncé")]);
    }

    #[test]
    fn trailing_whitespace() {
        assert_eq!(segment_by_script("周杰伦 "), vec![seg(Script::Han, "周杰伦")]);
    }

    #[test]
    fn mixed_han_latin_space() {
        assert_eq!(
            segment_by_script("周杰伦 Jay"),
            vec![seg(Script::Han, "周杰伦"), seg(Script::Latin, "Jay")]
        );
    }

    #[test]
    fn digits_with_latin_split_by_space() {
        assert_eq!(
            segment_by_script("mp3 music"),
            vec![seg(Script::Latin, "mp3"), seg(Script::Latin, "music")]
        );
    }
}
