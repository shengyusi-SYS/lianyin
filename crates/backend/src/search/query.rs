//! Complete query fragments and native-text ranking, independent of SQL scope.

use std::collections::BTreeSet;

use pinyin::ToPinyinMulti;
use unicode_normalization::UnicodeNormalization;
use unicode_script::Script;
use wana_kana::ConvertJapanese;

use super::{fts5_quote, normalize::han_pinyin_multi, segment_by_script};

const ORIGINAL_COLUMNS: &str = "{title_original artist_original album_original album_artist_original}";
const ALIAS_COLUMNS: &str = "{title_norm artist_norm album_norm album_artist_norm}";

/// Native text is positional. Romanizations remain a separate recall surface.
pub(crate) struct FuzzyQuery {
    pub matches: String,
    pub original: String,
    pub phrase: String,
}

impl FuzzyQuery {
    pub fn new(raw: &str) -> Option<Self> {
        let normalized = raw.nfkc().collect::<String>().to_lowercase();
        let mut required = Vec::new();
        let mut original = Vec::new();
        for segment in segment_by_script(&normalized) {
            let native = original_text(segment.text);
            if native.is_empty() {
                continue;
            }
            let prefix = !is_positional_script(segment.script);
            let native_match = column_phrase(ORIGINAL_COLUMNS, &native, prefix);
            original.push(native_match.clone());
            let mut alternatives = BTreeSet::new();
            match segment.script {
                Script::Han => {
                    // Querying native text must not degrade to one syllable or
                    // initials. Those remain available for explicit Latin input.
                    // Only use complete transliterations: the helper skips
                    // digits and characters outside the pinyin dictionary.
                    if segment
                        .text
                        .chars()
                        .filter(|ch| ch.is_alphanumeric())
                        .all(|ch| ch.to_pinyin_multi().is_some())
                    {
                        alternatives.extend(han_pinyin_multi(segment.text).joined);
                    }
                }
                Script::Hiragana | Script::Katakana => {
                    alternatives.insert(segment.text.to_romaji().split_whitespace().collect());
                }
                Script::Hangul => {
                    alternatives.insert(deunicode::deunicode(segment.text).split_whitespace().collect());
                }
                _ => {
                    alternatives.insert(deunicode::deunicode(segment.text));
                    alternatives.insert(segment.text.to_owned());
                }
            }
            let mut clauses = vec![native_match];
            for alias in alternatives {
                if !original_text(&alias).is_empty() {
                    clauses.push(column_phrase(ALIAS_COLUMNS, &alias, true));
                }
            }
            required.push(format!("({})", clauses.join(" OR ")));
        }
        if required.is_empty() {
            return None;
        }
        let phrase = original_text(&normalized);
        let prefix = normalized
            .chars()
            .rev()
            .find(|ch| ch.is_alphanumeric())
            .is_some_and(|ch| !is_positional_char(ch));
        Some(Self {
            matches: required.join(" AND "),
            original: original.join(" AND "),
            phrase: column_phrase(ORIGINAL_COLUMNS, &phrase, prefix),
        })
    }
}

fn column_phrase(columns: &str, text: &str, prefix: bool) -> String {
    format!("{columns} : {}{}", fts5_quote(text), if prefix { "*" } else { "" })
}

/// Preserve word order and repetitions; CJK characters get their own positions.
/// Other scripts retain complete native words instead of a bag of characters.
pub(crate) fn original_text(raw: &str) -> String {
    let normalized = raw.nfkc().collect::<String>().to_lowercase();
    let mut tokens = Vec::new();
    let mut word = String::new();
    for ch in normalized.chars() {
        if is_positional_char(ch) {
            flush_word(&mut word, &mut tokens);
            tokens.push(ch.to_string());
        } else if ch.is_alphanumeric()
            || (unicode_script::UnicodeScript::script(&ch) == Script::Inherited && !word.is_empty())
        {
            word.push(ch);
        } else {
            flush_word(&mut word, &mut tokens);
        }
    }
    flush_word(&mut word, &mut tokens);
    tokens.join(" ")
}

fn flush_word(word: &mut String, tokens: &mut Vec<String>) {
    if !word.is_empty() {
        tokens.push(std::mem::take(word));
    }
}

fn is_positional_char(ch: char) -> bool {
    is_positional_script(unicode_script::UnicodeScript::script(&ch))
}

fn is_positional_script(script: Script) -> bool {
    matches!(
        script,
        Script::Han | Script::Hiragana | Script::Katakana | Script::Hangul
    )
}
