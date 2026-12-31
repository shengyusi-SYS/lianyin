use std::fmt;

pub const NAME_MAX_CHARACTERS: usize = 64;
pub const NAME_MAX_BYTES: usize = 256;
pub const DESCRIPTION_MAX_CHARACTERS: usize = 1024;
pub const DESCRIPTION_MAX_BYTES: usize = 4096;
pub const NOTE_MAX_CHARACTERS: usize = 4096;
pub const NOTE_MAX_BYTES: usize = 16384;
pub const SEARCH_MAX_CHARACTERS: usize = 200;
pub const SEARCH_MAX_BYTES: usize = 800;
const ACCESS_MESSAGE_MAX_CHARACTERS: usize = 200;
const ACCESS_MESSAGE_MAX_BYTES: usize = 800;
pub const DIRECT_ADDRESS_MAX_CHARACTERS: usize = 260;
pub const DIRECT_ADDRESS_MAX_BYTES: usize = 260;
pub const EXTERNAL_SOURCE_URL_MAX_CHARACTERS: usize = 2048;
pub const EXTERNAL_SOURCE_URL_MAX_BYTES: usize = 8192;
pub const PORT_MAX_CHARACTERS: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserTextValidationError {
    Empty,
    TooManyCharacters { max: usize },
    TooManyBytes { max: usize },
    ForbiddenCharacter,
    InvalidFormat,
}

impl fmt::Display for UserTextValidationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => formatter.write_str("user text is empty"),
            Self::TooManyCharacters { max } => write!(formatter, "user text exceeds {max} characters"),
            Self::TooManyBytes { max } => write!(formatter, "user text exceeds {max} bytes"),
            Self::ForbiddenCharacter => formatter.write_str("user text contains a forbidden character"),
            Self::InvalidFormat => formatter.write_str("user text has an invalid format"),
        }
    }
}

impl std::error::Error for UserTextValidationError {}

pub fn normalize_required_name(value: &str) -> Result<String, UserTextValidationError> {
    normalize_single_line(value, NAME_MAX_CHARACTERS, NAME_MAX_BYTES, true)
}

pub fn normalize_optional_name(value: &str) -> Result<String, UserTextValidationError> {
    normalize_single_line(value, NAME_MAX_CHARACTERS, NAME_MAX_BYTES, false)
}

pub fn normalize_description(value: &str) -> Result<String, UserTextValidationError> {
    normalize_multiline(value, DESCRIPTION_MAX_CHARACTERS, DESCRIPTION_MAX_BYTES)
}

pub fn normalize_note(value: &str) -> Result<String, UserTextValidationError> {
    normalize_multiline(value, NOTE_MAX_CHARACTERS, NOTE_MAX_BYTES)
}

pub fn normalize_search(value: &str) -> Result<String, UserTextValidationError> {
    normalize_single_line(value, SEARCH_MAX_CHARACTERS, SEARCH_MAX_BYTES, false)
}

/// Exact retries compare the original message, including whitespace and absence.
pub fn validate_access_message(message: Option<&str>) -> Result<(), UserTextValidationError> {
    let Some(value) = message else { return Ok(()) };
    validate_characters_and_length(
        value,
        ACCESS_MESSAGE_MAX_CHARACTERS,
        ACCESS_MESSAGE_MAX_BYTES,
        is_allowed_single_line_character,
    )
}

pub fn normalize_direct_address(value: &str) -> Result<String, UserTextValidationError> {
    parse_direct_address(value)?;
    Ok(value.trim().to_owned())
}

pub fn parse_direct_address(value: &str) -> Result<(&str, u16), UserTextValidationError> {
    use UserTextValidationError::InvalidFormat;
    let value = value.trim();
    validate_characters_and_length(
        value,
        DIRECT_ADDRESS_MAX_CHARACTERS,
        DIRECT_ADDRESS_MAX_BYTES,
        is_allowed_single_line_character,
    )?;
    let (host, port) = value.rsplit_once(':').ok_or(InvalidFormat)?;
    let port = port.parse::<std::num::NonZeroU16>().map_err(|_| InvalidFormat)?;
    let host = if let Some(ip) = host.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        ip.parse::<std::net::Ipv6Addr>().map_err(|_| InvalidFormat)?;
        ip
    } else if host.is_empty() || host.contains([':', '[', ']', '/', '@']) || host.contains(char::is_whitespace) {
        return Err(InvalidFormat);
    } else {
        host
    };
    Ok((host, port.get()))
}

/// User-entered connection URL, not a path received from the server.
pub fn normalize_external_source_url(value: &str) -> Result<String, UserTextValidationError> {
    normalize_single_line(
        value,
        EXTERNAL_SOURCE_URL_MAX_CHARACTERS,
        EXTERNAL_SOURCE_URL_MAX_BYTES,
        true,
    )
}

pub fn is_allowed_single_line_character(value: char) -> bool {
    !matches!(
        value,
        '\u{0000}'..='\u{001f}' | '\u{007f}'..='\u{009f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
    )
}

pub fn is_allowed_multiline_character(value: char) -> bool {
    value == '\n'
        || value == '\t'
        || !matches!(
            value,
            '\u{0000}'..='\u{001f}'
                | '\u{007f}'..='\u{009f}'
                | '\u{202a}'..='\u{202e}'
                | '\u{2066}'..='\u{2069}'
        )
}

pub fn sanitize_remote_identity_display_name(value: &str) -> String {
    let filtered: String = value
        .chars()
        .filter(|character| {
            !character.is_control()
                && !matches!(
                    *character,
                    '\u{061c}'
                        | '\u{200e}'
                        | '\u{200f}'
                        | '\u{202a}'..='\u{202e}'
                        | '\u{2066}'..='\u{2069}'
                )
        })
        .collect();
    let trimmed = filtered.trim();
    let mut sanitized = String::new();
    for character in trimmed.chars().take(NAME_MAX_CHARACTERS) {
        if sanitized.len() + character.len_utf8() > NAME_MAX_BYTES {
            break;
        }
        sanitized.push(character);
    }
    sanitized
}

fn normalize_single_line(
    value: &str,
    max_characters: usize,
    max_bytes: usize,
    required: bool,
) -> Result<String, UserTextValidationError> {
    let normalized = value.trim();
    if required && normalized.is_empty() {
        return Err(UserTextValidationError::Empty);
    }
    validate_characters_and_length(normalized, max_characters, max_bytes, is_allowed_single_line_character)?;
    Ok(normalized.to_string())
}

fn normalize_multiline(
    value: &str,
    max_characters: usize,
    max_bytes: usize,
) -> Result<String, UserTextValidationError> {
    let normalized = value.replace("\r\n", "\n").replace('\r', "\n");
    validate_characters_and_length(&normalized, max_characters, max_bytes, is_allowed_multiline_character)?;
    Ok(normalized)
}

fn validate_characters_and_length(
    value: &str,
    max_characters: usize,
    max_bytes: usize,
    is_allowed: fn(char) -> bool,
) -> Result<(), UserTextValidationError> {
    if value.chars().any(|character| !is_allowed(character)) {
        return Err(UserTextValidationError::ForbiddenCharacter);
    }
    if value.chars().count() > max_characters {
        return Err(UserTextValidationError::TooManyCharacters { max: max_characters });
    }
    if value.len() > max_bytes {
        return Err(UserTextValidationError::TooManyBytes { max: max_bytes });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_text_required_name_trims_and_accepts_unicode_at_boundaries() {
        let ascii_64 = "a".repeat(64);
        assert_eq!(normalize_required_name(&format!("  {ascii_64}  ")).unwrap(), ascii_64);

        let emoji_64 = "😀".repeat(64);
        let normalized = normalize_required_name(&emoji_64).unwrap();
        assert_eq!(normalized, emoji_64);
        assert_eq!(normalized.chars().count(), 64);
        assert_eq!(normalized.len(), 256);
    }

    #[test]
    fn user_text_required_name_rejects_empty_and_dual_length_overflow() {
        assert_eq!(
            normalize_required_name(" \u{3000}\t"),
            Err(UserTextValidationError::Empty)
        );
        assert_eq!(
            normalize_required_name(&"a".repeat(65)),
            Err(UserTextValidationError::TooManyCharacters { max: 64 })
        );
    }

    #[test]
    fn user_text_single_line_rejects_controls_and_bidi_controls() {
        for forbidden in ['\0', '\n', '\r', '\t', '\u{0085}', '\u{202e}', '\u{2067}'] {
            assert!(!is_allowed_single_line_character(forbidden));
            assert_eq!(
                normalize_required_name(&format!("safe{forbidden}name")),
                Err(UserTextValidationError::ForbiddenCharacter)
            );
        }
        assert!(is_allowed_single_line_character('音'));
        assert!(is_allowed_single_line_character('😀'));
    }

    #[test]
    fn user_text_multiline_normalizes_newlines_and_rejects_other_controls() {
        assert_eq!(normalize_description("a\r\nb\rc\n\td").unwrap(), "a\nb\nc\n\td");
        assert_eq!(normalize_note("a\r\nb").unwrap(), "a\nb");
        for forbidden in ['\0', '\u{000b}', '\u{0085}', '\u{202a}', '\u{2069}'] {
            assert!(!is_allowed_multiline_character(forbidden));
            assert_eq!(
                normalize_description(&format!("safe{forbidden}text")),
                Err(UserTextValidationError::ForbiddenCharacter)
            );
        }
        assert!(is_allowed_multiline_character('\n'));
        assert!(is_allowed_multiline_character('\t'));
    }

    #[test]
    fn user_text_optional_name_allows_trimmed_empty_and_other_fields_use_their_limits() {
        assert_eq!(normalize_optional_name(" \u{3000} ").unwrap(), "");
        assert_eq!(normalize_search(" \u{3000} ").unwrap(), "");
        assert_eq!(normalize_search("  搜索 😀  ").unwrap(), "搜索 😀");
        assert_eq!(
            normalize_direct_address("  example.com:12121  ").unwrap(),
            "example.com:12121"
        );
        assert_eq!(normalize_description(&"a".repeat(1024)).unwrap(), "a".repeat(1024));
        assert_eq!(
            normalize_description(&"a".repeat(1025)),
            Err(UserTextValidationError::TooManyCharacters { max: 1024 })
        );
        assert_eq!(normalize_description(&"😀".repeat(1024)).unwrap().len(), 4096);
        assert_eq!(normalize_note(&"a".repeat(4096)).unwrap(), "a".repeat(4096));
        assert_eq!(
            normalize_note(&"a".repeat(4097)),
            Err(UserTextValidationError::TooManyCharacters { max: 4096 })
        );
        assert_eq!(normalize_search(&"a".repeat(200)).unwrap(), "a".repeat(200));
        assert_eq!(
            normalize_search(&"a".repeat(201)),
            Err(UserTextValidationError::TooManyCharacters { max: 200 })
        );
        assert_eq!(
            normalize_direct_address(&format!("{}:12345", "a".repeat(254)))
                .unwrap()
                .len(),
            260
        );
        assert_eq!(
            normalize_direct_address(&format!("{}:123", "😀".repeat(64)))
                .unwrap()
                .len(),
            260
        );
        assert_eq!(
            normalize_direct_address(&"😀".repeat(66)),
            Err(UserTextValidationError::TooManyBytes { max: 260 })
        );
    }

    #[test]
    fn user_text_remote_identity_sanitizes_controls_trims_and_respects_dual_limits() {
        let raw = format!(" \u{061c}Safe\u{200e}\u{202e}\nName{}suffix ", "😀".repeat(80));
        let sanitized = sanitize_remote_identity_display_name(&raw);
        assert_eq!(sanitized, format!("SafeName{}", "😀".repeat(56)));
        assert_eq!(sanitized.chars().count(), 64);
        assert_eq!(sanitized.len(), 232);

        let emoji_only = sanitize_remote_identity_display_name(&"😀".repeat(80));
        assert_eq!(emoji_only, "😀".repeat(64));
        assert_eq!(emoji_only.chars().count(), 64);
        assert_eq!(emoji_only.len(), 256);
        assert_eq!(sanitize_remote_identity_display_name("\u{202e}\n\t"), "");
    }
}
