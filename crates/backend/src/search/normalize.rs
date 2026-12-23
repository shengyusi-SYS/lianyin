//! 多语言搜索归一化：写入侧 `normalize_field` + 查询侧 `normalize_query`。
//!
//! 扩展列保留拼音／罗马字 token；原文位置和完整片段查询由 `query` 持有。
//! 查询不能用任意一个派生音节替代整个原文片段。

use std::collections::BTreeSet;

use pinyin::ToPinyinMulti;
use unicode_normalization::UnicodeNormalization;
use unicode_script::{Script, UnicodeScript};
use wana_kana::ConvertJapanese;

use crate::search::segment::{Segment, segment_by_script};

/// 单个汉字所有读音及派生形态。
#[derive(Debug, Clone, Default)]
pub struct HanPinyin {
    /// 所有汉字所有读音展开的音节（去重前保留来源顺序，由上层统一放入 BTreeSet）。
    pub syllables: Vec<String>,
    /// 连写：按位置组合枚举的拼音串。当整体组合数 > `JOINED_CAP` 时降级为"每位仅取首读音"。
    pub joined: Vec<String>,
    /// 首字首读音的首字母串，如 `周杰伦` → `zjl`。
    pub initials: String,
}

/// 多音字连写组合爆炸上限，超过则降级。与 spec §7 一致。
const JOINED_CAP: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScriptBucket {
    Empty = 0,
    Latin = 1,
    Han = 2,
    Hiragana = 3,
    Katakana = 4,
    Hangul = 5,
    Other = 6,
}

impl ScriptBucket {
    pub fn as_i64(self) -> i64 {
        self as i64
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextSortParts {
    pub sort_key: String,
    pub script_bucket: ScriptBucket,
    pub script_local_key: String,
}

/// 计算汉字串的多音字拼音结构。
pub fn han_pinyin_multi(han: &str) -> HanPinyin {
    // 每个汉字对应一组候选拼音（去重，保留顺序）。非汉字字符跳过。
    let mut per_char: Vec<Vec<&'static str>> = Vec::new();
    for ch in han.chars() {
        let Some(multi) = ch.to_pinyin_multi() else {
            continue;
        };
        let mut seen = BTreeSet::new();
        let mut readings: Vec<&'static str> = Vec::new();
        for py in multi.into_iter() {
            let p = py.plain();
            if seen.insert(p) {
                readings.push(p);
            }
        }
        if !readings.is_empty() {
            per_char.push(readings);
        }
    }

    if per_char.is_empty() {
        return HanPinyin::default();
    }

    // syllables：所有位所有读音
    let mut syllables: Vec<String> = Vec::new();
    for readings in &per_char {
        for r in readings {
            syllables.push((*r).to_string());
        }
    }

    // 计算连写组合数，超过上限降级
    let total = per_char
        .iter()
        .fold(1_usize, |count, readings| count.saturating_mul(readings.len()));
    let joined: Vec<String> = if total > JOINED_CAP {
        // 降级：每位仅取首读音
        let fallback: String = per_char.iter().map(|r| r[0]).collect::<Vec<_>>().concat();
        vec![fallback]
    } else {
        let mut acc: Vec<String> = vec![String::new()];
        for readings in &per_char {
            let mut next: Vec<String> = Vec::with_capacity(acc.len() * readings.len());
            for base in &acc {
                for r in readings {
                    let mut s = base.clone();
                    s.push_str(r);
                    next.push(s);
                }
            }
            acc = next;
        }
        acc
    };

    // initials：首字首读音的首字母串
    let initials: String = per_char
        .iter()
        .filter_map(|r| r.first().and_then(|s| s.chars().next()))
        .collect();

    HanPinyin {
        syllables,
        joined,
        initials,
    }
}

/// 把一个 `Segment` 的所有派生 token 注入到 `out`。
pub fn expand_segment_tokens(seg: &Segment<'_>, out: &mut BTreeSet<String>) {
    let text = seg.text;
    match seg.script {
        Script::Han => {
            // 逐字
            for ch in text.chars() {
                push_lower(out, &ch.to_string());
            }
            // 多音字拼音
            let hp = han_pinyin_multi(text);
            for s in hp.syllables {
                push_lower(out, &s);
            }
            for j in hp.joined {
                push_lower(out, &j);
            }
            if !hp.initials.is_empty() {
                push_lower(out, &hp.initials);
            }
        }
        Script::Hiragana | Script::Katakana => {
            for ch in text.chars() {
                push_lower(out, &ch.to_string());
            }
            let romaji = text.to_romaji();
            let mut joined = String::new();
            for part in romaji.split_whitespace() {
                if !part.is_empty() {
                    push_lower(out, part);
                    joined.push_str(part);
                }
            }
            if !joined.is_empty() {
                push_lower(out, &joined);
            }
        }
        Script::Hangul => {
            for ch in text.chars() {
                push_lower(out, &ch.to_string());
            }
            let romaja = deunicode::deunicode(text);
            let mut joined = String::new();
            for part in romaja.split_whitespace() {
                if !part.is_empty() {
                    push_lower(out, part);
                    joined.push_str(part);
                }
            }
            if !joined.is_empty() {
                push_lower(out, &joined);
            }
        }
        Script::Latin | Script::Common | Script::Inherited => {
            // 原文小写带重音（保真召回）
            push_lower(out, text);
            // 去重音版本（FTS5 的 remove_diacritics 在写入/查询两侧都会做，但这里额外给一份
            // 纯 ASCII 以便 `normalize_field` 输出也是 ASCII-friendly）
            let deunicoded = deunicode::deunicode(text);
            if !deunicoded.is_empty() {
                push_lower(out, &deunicoded);
            }
        }
        _ => {
            // 其他 Script（阿拉伯、希腊、西里尔等）逐字 + deunicode 兜底
            for ch in text.chars() {
                push_lower(out, &ch.to_string());
            }
            let d = deunicode::deunicode(text);
            if !d.is_empty() {
                push_lower(out, &d);
            }
        }
    }
}

fn push_lower(out: &mut BTreeSet<String>, s: &str) {
    let t = s.trim();
    if t.is_empty() {
        return;
    }
    out.insert(t.to_lowercase());
}

/// 写入侧归一化：返回所有派生 token 扁平化后空格拼接的字符串。
pub fn normalize_field(raw: &str) -> String {
    if raw.trim().is_empty() {
        return String::new();
    }
    let pre: String = raw.nfkc().collect();
    let mut tokens: BTreeSet<String> = BTreeSet::new();
    for seg in segment_by_script(&pre) {
        expand_segment_tokens(&seg, &mut tokens);
    }
    tokens.into_iter().collect::<Vec<_>>().join(" ")
}

/// Complete query fragments; native positions and romanizations are separate.
pub fn normalize_query(raw: &str) -> String {
    super::query::FuzzyQuery::new(raw)
        .map(|query| query.matches)
        .unwrap_or_default()
}

/// 字段内 exact/prefix 查询 key：只做单值规范化，不展开为 token bag。
pub fn build_exact_match_key(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let normalized: String = trimmed.nfkc().collect();
    deunicode::deunicode(&normalized)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// 多语言排序 key：用于数据库 ORDER BY，不复用 FTS token bag。
pub fn build_sort_key(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let normalized: String = trimmed.nfkc().collect();
    let mut out = String::new();
    for seg in segment_by_script(&normalized) {
        match seg.script {
            Script::Han => {
                for ch in seg.text.chars() {
                    if let Some(py) = ch.to_pinyin_multi().and_then(|readings| readings.into_iter().next()) {
                        out.push_str(py.plain());
                    } else {
                        out.push(ch);
                    }
                }
            }
            Script::Katakana => out.push_str(&seg.text.to_hiragana()),
            Script::Hiragana | Script::Hangul => out.push_str(seg.text),
            Script::Latin | Script::Common | Script::Inherited => out.push_str(&deunicode::deunicode(seg.text)),
            _ => out.push_str(&deunicode::deunicode(seg.text)),
        }
        out.push(' ');
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

pub fn build_script_sort_parts(raw: &str) -> TextSortParts {
    let normalized = normalized_sort_text(raw);
    if normalized.is_empty() {
        return TextSortParts {
            sort_key: String::new(),
            script_bucket: ScriptBucket::Empty,
            script_local_key: String::new(),
        };
    }

    let script_bucket = detect_script_bucket(&normalized);
    let script_local_key = match script_bucket {
        ScriptBucket::Empty => String::new(),
        ScriptBucket::Latin => fold_latin_key(&normalized),
        ScriptBucket::Han | ScriptBucket::Hiragana | ScriptBucket::Hangul => normalized.clone(),
        ScriptBucket::Katakana => normalized.to_hiragana(),
        ScriptBucket::Other => {
            let folded = deunicode::deunicode(&normalized)
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .to_lowercase();
            if folded.is_empty() { normalized.clone() } else { folded }
        }
    };

    TextSortParts {
        sort_key: build_sort_key(&normalized),
        script_bucket,
        script_local_key,
    }
}

fn normalized_sort_text(raw: &str) -> String {
    raw.nfkc().collect::<String>().trim().to_string()
}

fn fold_latin_key(raw: &str) -> String {
    deunicode::deunicode(raw)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn detect_script_bucket(normalized: &str) -> ScriptBucket {
    for ch in normalized.chars() {
        let script = ch.script();
        if should_skip_for_bucket(ch, script) {
            continue;
        }
        return match script {
            Script::Latin => ScriptBucket::Latin,
            Script::Han => ScriptBucket::Han,
            Script::Hiragana => ScriptBucket::Hiragana,
            Script::Katakana => ScriptBucket::Katakana,
            Script::Hangul => ScriptBucket::Hangul,
            Script::Common | Script::Inherited if ch.is_alphanumeric() || latin_like_char(ch) => ScriptBucket::Latin,
            _ => ScriptBucket::Other,
        };
    }

    ScriptBucket::Empty
}

fn should_skip_for_bucket(ch: char, script: Script) -> bool {
    ch.is_whitespace()
        || ch.is_control()
        || (matches!(script, Script::Common | Script::Inherited) && !ch.is_alphanumeric())
}

fn latin_like_char(ch: char) -> bool {
    let folded = deunicode::deunicode(&ch.to_string());
    !folded.is_empty() && folded.chars().any(|folded_char| folded_char.is_ascii_alphanumeric())
}

#[cfg(test)]
mod tests {
    use super::{ScriptBucket, build_script_sort_parts};

    #[test]
    fn build_script_local_key_distinguishes_hiragana_and_katakana_buckets() {
        let hiragana = build_script_sort_parts("あい");
        let katakana = build_script_sort_parts("アイ");
        assert_eq!(hiragana.script_bucket, ScriptBucket::Hiragana);
        assert_eq!(katakana.script_bucket, ScriptBucket::Katakana);
        assert_eq!(hiragana.script_local_key, "あい");
        assert_eq!(katakana.script_local_key, "あい");
    }

    #[test]
    fn build_script_sort_parts_ignores_leading_whitespace_symbol_and_emoji_for_bucket_detection() {
        let parts = build_script_sort_parts("  🎵 --周杰伦");
        assert_eq!(parts.script_bucket, ScriptBucket::Han);
        assert_eq!(parts.script_local_key, "🎵 --周杰伦");
    }

    #[test]
    fn build_script_sort_parts_folds_accented_and_fullwidth_latin_into_latin_bucket() {
        let accented = build_script_sort_parts("Äi");
        let fullwidth = build_script_sort_parts("Ａｉ");
        assert_eq!(accented.script_bucket, ScriptBucket::Latin);
        assert_eq!(fullwidth.script_bucket, ScriptBucket::Latin);
        assert_eq!(accented.script_local_key, "ai");
        assert_eq!(fullwidth.script_local_key, "ai");
    }
}

#[cfg(test)]
mod write_tests {
    use super::*;

    #[test]
    fn empty_field() {
        assert_eq!(normalize_field(""), "");
        assert_eq!(normalize_field("   "), "");
    }

    #[test]
    fn pure_latin() {
        let out = normalize_field("Jay");
        assert!(out.split_whitespace().any(|t| t == "jay"));
    }

    #[test]
    fn beyonce_has_both_forms() {
        let out = normalize_field("Beyoncé");
        let toks: Vec<&str> = out.split_whitespace().collect();
        assert!(toks.contains(&"beyonce"), "got: {out}");
        assert!(toks.contains(&"beyoncé"), "got: {out}");
    }

    #[test]
    fn zhou_jay_lun_tokens() {
        let out = normalize_field("周杰伦");
        let toks: Vec<&str> = out.split_whitespace().collect();
        // 逐字
        for ch in ["周", "杰", "伦"] {
            assert!(toks.contains(&ch), "missing {ch}: {out}");
        }
        // 音节
        for s in ["zhou", "jie", "lun"] {
            assert!(toks.contains(&s), "missing {s}: {out}");
        }
        // 连写 + 首字母
        assert!(toks.contains(&"zhoujielun"), "missing zhoujielun: {out}");
        assert!(toks.contains(&"zjl"), "missing zjl: {out}");
    }

    #[test]
    fn chongqing_multi_reading() {
        // 重庆：'重' 多音字 chong/zhong；'庆' qing
        let out = normalize_field("重庆");
        let toks: Vec<&str> = out.split_whitespace().collect();
        for s in ["chong", "zhong", "qing", "chongqing", "zhongqing"] {
            assert!(toks.contains(&s), "missing {s}: {out}");
        }
    }

    #[test]
    fn qili_xiang() {
        let out = normalize_field("七里香");
        let toks: Vec<&str> = out.split_whitespace().collect();
        for s in ["qi", "li", "xiang", "qilixiang", "qlx"] {
            assert!(toks.contains(&s), "missing {s}: {out}");
        }
    }

    #[test]
    fn utada_hikaru() {
        let out = normalize_field("宇多田ヒカル");
        let toks: Vec<&str> = out.split_whitespace().collect();
        // 汉字部分
        assert!(toks.contains(&"宇"));
        assert!(toks.contains(&"yu"));
        // 片假名部分
        assert!(toks.contains(&"ヒ"));
        assert!(toks.iter().any(|t| *t == "hikaru"), "missing hikaru in {out}");
    }

    #[test]
    fn bangtan_hangul() {
        let out = normalize_field("방탄소년단");
        let toks: Vec<&str> = out.split_whitespace().collect();
        // 逐字
        assert!(toks.contains(&"방"));
        // deunicode 罗马音：banghtansonyeondan 或类似；至少包含 "bang" 起始的某个 joined token
        assert!(toks.iter().any(|t| t.starts_with("bang")), "no bang* token in {out}");
    }

    #[test]
    fn token_ordering_is_stable() {
        // BTreeSet → Vec 顺序应稳定可重复
        let a = normalize_field("周杰伦");
        let b = normalize_field("周杰伦");
        assert_eq!(a, b);
    }

    #[test]
    fn joined_cap_degrades_to_first_reading() {
        // 构造 4 个全多音字：每个 2 读音 → 2^4 = 16 > JOINED_CAP=8，应降级为单一 joined
        let hp = han_pinyin_multi("重重重重");
        assert_eq!(hp.joined.len(), 1);
    }

    #[test]
    fn nfkc_normalization() {
        // 全角 Ａ 应经 nfkc → 半角 a
        let out = normalize_field("Ａ");
        assert!(out.split_whitespace().any(|t| t == "a"), "got: {out}");
    }

    #[test]
    fn exact_match_key_folds_case_width_and_accents() {
        assert_eq!(build_exact_match_key(" Ｂeyoncé "), "beyonce");
    }

    #[test]
    fn title_sort_key_uses_pinyin_for_chinese() {
        assert!(build_sort_key("阿杜") < build_sort_key("周杰伦"));
    }

    #[test]
    fn artist_sort_key_folds_accents_for_latin() {
        assert_eq!(build_sort_key("Beyoncé"), "beyonce");
    }

    #[test]
    fn japanese_kana_sort_key_normalizes_katakana_to_hiragana() {
        assert_eq!(build_sort_key("ヒカル"), build_sort_key("ひかる"));
    }

    #[test]
    fn hangul_sort_key_preserves_normalized_syllable_order() {
        assert!(build_sort_key("가") < build_sort_key("나"));
    }
}
