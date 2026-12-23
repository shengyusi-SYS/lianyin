/// Literal arguments for POSIX shells.
#[cfg(any(not(windows), test))]
pub(super) fn posix(value: &str) -> String {
    if simple(value) {
        value.into()
    } else {
        format!("'{}'", value.replace('\'', "'\"'\"'"))
    }
}

/// Arguments for cmd.exe, using Windows native command-line quoting.
#[cfg(any(windows, test))]
pub(super) fn cmd(value: &str) -> String {
    if simple(value) {
        return value.to_owned();
    }
    let mut escaped = String::new();
    for ch in cmd_quoted(value).chars() {
        if matches!(ch, '^' | '&' | '|' | '<' | '>' | '(' | ')' | '"' | '%') {
            escaped.push('^');
        }
        escaped.push(ch);
    }
    escaped
}

/// cmd.exe needs actual shell quotes around an executable path containing spaces.
#[cfg(any(windows, test))]
pub(super) fn cmd_program(value: &str) -> String {
    if simple(value) {
        value.to_owned()
    } else {
        value.split('%').map(cmd_quoted).collect::<Vec<_>>().join("^%")
    }
}

#[cfg(any(windows, test))]
fn cmd_quoted(value: &str) -> String {
    let mut result = String::from("\"");
    let mut slashes = 0;
    for ch in value.chars() {
        if ch == '\\' {
            slashes += 1;
            continue;
        }
        result.extend(std::iter::repeat_n(
            '\\',
            if ch == '"' { slashes * 2 + 1 } else { slashes },
        ));
        result.push(ch);
        slashes = 0;
    }
    result.extend(std::iter::repeat_n('\\', slashes * 2));
    result.push('"');
    result
}

/// PowerShell parses literals before passing them to a native executable.
/// 5.1 and Legacy mode need an extra Windows command-line escaping pass.
#[cfg(any(windows, test))]
pub(super) fn powershell(value: &str) -> String {
    let literal = |s: &str| {
        if simple(s) {
            s.into()
        } else {
            format!("'{}'", s.replace('\'', "''"))
        }
    };
    let mut legacy = String::new();
    let mut slashes = 0;
    for ch in value.chars() {
        if ch == '\\' {
            slashes += 1;
            continue;
        }
        legacy.extend(std::iter::repeat_n(
            '\\',
            if ch == '"' { slashes * 2 + 1 } else { slashes },
        ));
        legacy.push(ch);
        slashes = 0;
    }
    legacy.extend(std::iter::repeat_n(
        '\\',
        slashes * if value.contains(char::is_whitespace) { 2 } else { 1 },
    ));
    if value.is_empty() {
        legacy = "\"\"".into();
    }
    if legacy == value {
        return literal(value);
    }
    format!(
        "$(if ($PSNativeCommandArgumentPassing -in @('Standard','Windows')) {{ {} }} else {{ {} }})",
        literal(value),
        literal(&legacy)
    )
}

fn simple(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_./:-".contains(&b))
}
