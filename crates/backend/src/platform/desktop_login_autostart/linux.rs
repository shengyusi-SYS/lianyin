use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use lianyin_share::structs::invoke::DesktopLoginAutostartUnknownReason;
use tracing::warn;

use super::descriptor::DesktopLoginAutostartDescriptor;
use super::provider::{DesktopLoginAutostartProvider, DesktopLoginAutostartProviderState};

pub(crate) struct LinuxDesktopLoginAutostartProvider {
    descriptor: DesktopLoginAutostartDescriptor,
}

impl LinuxDesktopLoginAutostartProvider {
    pub(crate) fn new(descriptor: DesktopLoginAutostartDescriptor) -> Self {
        Self { descriptor }
    }

    fn autostart_file(&self) -> Result<PathBuf> {
        let config_dir = dirs::config_dir().context("resolve XDG config directory")?;
        Ok(config_dir
            .join("autostart")
            .join(format!("{}.desktop", self.descriptor.app_id)))
    }
}

impl DesktopLoginAutostartProvider for LinuxDesktopLoginAutostartProvider {
    #[tracing::instrument(skip_all, fields(app_id = %self.descriptor.app_id, platform = "linux", autostart_path = tracing::field::Empty))]
    fn enable(&self) -> Result<()> {
        if let Some(reason) = self.descriptor.validation_unknown_reason() {
            warn!(
                ?reason,
                recoverable = false,
                executable_path = %self.descriptor.executable_path.display(),
                "Desktop login autostart descriptor is not writable"
            );
            anyhow::bail!("desktop login autostart descriptor is not writable: {reason:?}");
        }

        let path = self.autostart_file()?;
        record_autostart_path(&path);
        if let Some(parent) = path.parent() {
            if let Err(error) = fs::create_dir_all(parent) {
                warn!(error = %error, recoverable = true, path = %parent.display(), "Failed to create Linux autostart directory");
                return Err(error).with_context(|| format!("create autostart dir {}", parent.display()));
            }
        }

        if let Err(error) = fs::write(&path, render_desktop_entry(&self.descriptor)) {
            warn!(error = %error, recoverable = true, path = %path.display(), "Failed to write Linux autostart file");
            return Err(error).with_context(|| format!("write autostart file {}", path.display()));
        }

        Ok(())
    }

    #[tracing::instrument(skip_all, fields(app_id = %self.descriptor.app_id, platform = "linux", autostart_path = tracing::field::Empty))]
    fn disable(&self) -> Result<()> {
        let path = self.autostart_file()?;
        record_autostart_path(&path);

        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(error) => {
                warn!(error = %error, recoverable = true, path = %path.display(), "Failed to remove Linux autostart file");
                Err(error).with_context(|| format!("remove autostart file {}", path.display()))
            }
        }
    }

    #[tracing::instrument(skip_all, fields(app_id = %self.descriptor.app_id, platform = "linux", autostart_path = tracing::field::Empty))]
    fn read_state(&self) -> Result<DesktopLoginAutostartProviderState> {
        let path = self.autostart_file()?;
        record_autostart_path(&path);

        match fs::read_to_string(&path) {
            Ok(content) => Ok(parse_desktop_entry_state_with_exists(
                &content,
                &self.descriptor,
                |path| path.exists(),
            )),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(DesktopLoginAutostartProviderState::Disabled),
            Err(error) => {
                warn!(error = %error, recoverable = true, path = %path.display(), "Failed to read Linux autostart file");
                Err(error).with_context(|| format!("read autostart file {}", path.display()))
            }
        }
    }

    fn can_modify(&self) -> bool {
        self.descriptor.validation_unknown_reason().is_none()
    }

    fn modification_unavailable_reason(&self) -> DesktopLoginAutostartUnknownReason {
        self.descriptor
            .validation_unknown_reason()
            .unwrap_or(DesktopLoginAutostartUnknownReason::UnsupportedPackageLayout)
    }
}

fn record_autostart_path(path: &Path) {
    tracing::Span::current().record("autostart_path", tracing::field::display(path.display()));
}

fn render_desktop_entry(descriptor: &DesktopLoginAutostartDescriptor) -> String {
    format!(
        "[Desktop Entry]\nType=Application\nVersion=1.0\nName={}\nExec={}\nTerminal=false\nHidden=false\nX-GNOME-Autostart-enabled=true\n",
        descriptor.app_name,
        render_exec(descriptor)
    )
}

fn render_exec(descriptor: &DesktopLoginAutostartDescriptor) -> String {
    expected_argv(descriptor)
        .iter()
        .map(|arg| render_exec_arg(arg))
        .collect::<Vec<_>>()
        .join(" ")
}

fn render_exec_arg(arg: &str) -> String {
    let mut rendered = String::with_capacity(arg.len() + 2);
    rendered.push('"');

    for ch in arg.chars() {
        match ch {
            '\\' => rendered.push_str("\\\\\\\\"),
            '"' => rendered.push_str("\\\\\""),
            '`' => rendered.push_str("\\\\`"),
            '$' => rendered.push_str("\\\\$"),
            '%' => rendered.push_str("%%"),
            _ => rendered.push(ch),
        }
    }

    rendered.push('"');
    rendered
}

fn parse_exec_to_argv(exec: &str) -> Result<Vec<String>> {
    let exec = unescape_desktop_entry_string_value(exec)?;
    let mut argv = Vec::new();
    let mut chars = exec.chars().peekable();

    loop {
        while matches!(chars.peek(), Some(ch) if ch.is_ascii_whitespace()) {
            chars.next();
        }

        if chars.peek().is_none() {
            break;
        }

        let Some(first) = chars.next() else {
            break;
        };

        if first != '"' {
            let mut arg = String::new();
            arg.push(parse_exec_unquoted_char(first)?);
            while let Some(&ch) = chars.peek() {
                if ch.is_ascii_whitespace() {
                    break;
                }
                chars.next();
                arg.push(parse_exec_unquoted_char(ch)?);
            }
            argv.push(arg);
            continue;
        }

        let mut arg = String::new();
        loop {
            let ch = chars.next().context("unterminated quoted desktop entry Exec argv")?;
            match ch {
                '"' => break,
                '\\' => {
                    let escaped = chars.next().context("unterminated desktop entry Exec escape")?;
                    match escaped {
                        '\\' | '"' | '`' | '$' => arg.push(escaped),
                        _ => anyhow::bail!("unsupported desktop entry Exec escape"),
                    }
                }
                '%' => match chars.next() {
                    Some('%') => arg.push('%'),
                    _ => anyhow::bail!("unsupported desktop entry Exec field code"),
                },
                _ => arg.push(ch),
            }
        }

        if chars.peek().is_some_and(|ch| !ch.is_ascii_whitespace()) {
            anyhow::bail!("desktop entry Exec argv must be separated by whitespace");
        }

        argv.push(arg);
    }

    Ok(argv)
}

fn parse_exec_unquoted_char(ch: char) -> Result<char> {
    match ch {
        '"' | '\'' | '\\' | '>' | '<' | '~' | '|' | '&' | ';' | '$' | '*' | '?' | '#' | '(' | ')' | '`' => {
            anyhow::bail!("reserved character in unquoted desktop entry Exec argv")
        }
        '%' => anyhow::bail!("unsupported desktop entry Exec field code"),
        _ => Ok(ch),
    }
}

fn unescape_desktop_entry_string_value(value: &str) -> Result<String> {
    let mut unescaped = String::with_capacity(value.len());
    let mut chars = value.chars();

    while let Some(ch) = chars.next() {
        if ch != '\\' {
            unescaped.push(ch);
            continue;
        }

        let escaped = chars.next().context("unterminated desktop entry string escape")?;
        match escaped {
            's' => unescaped.push(' '),
            'n' => unescaped.push('\n'),
            't' => unescaped.push('\t'),
            'r' => unescaped.push('\r'),
            '\\' => unescaped.push('\\'),
            _ => {
                unescaped.push('\\');
                unescaped.push(escaped);
            }
        }
    }

    Ok(unescaped)
}

fn expected_argv(descriptor: &DesktopLoginAutostartDescriptor) -> Vec<String> {
    let mut argv = Vec::with_capacity(descriptor.args.len() + 1);
    argv.push(descriptor.executable_path.to_string_lossy().into_owned());
    argv.extend(descriptor.args.iter().cloned());
    argv
}

fn parse_desktop_entry_state_with_exists(
    content: &str,
    descriptor: &DesktopLoginAutostartDescriptor,
    executable_exists: impl Fn(&Path) -> bool,
) -> DesktopLoginAutostartProviderState {
    let Some(entry) = parse_desktop_entry(content) else {
        return DesktopLoginAutostartProviderState::Unknown(DesktopLoginAutostartUnknownReason::InvalidOsEntry);
    };
    let Some(found_exec) = entry.exec else {
        return DesktopLoginAutostartProviderState::Unknown(DesktopLoginAutostartUnknownReason::InvalidOsEntry);
    };
    let Ok(found_argv) = parse_exec_to_argv(&found_exec) else {
        return DesktopLoginAutostartProviderState::Unknown(DesktopLoginAutostartUnknownReason::InvalidOsEntry);
    };
    let Some(found_executable) = found_argv.first() else {
        return DesktopLoginAutostartProviderState::Unknown(DesktopLoginAutostartUnknownReason::InvalidOsEntry);
    };

    if !executable_exists(Path::new(found_executable)) {
        return DesktopLoginAutostartProviderState::Broken { found: found_exec };
    }

    if found_exec != render_exec(descriptor) {
        return DesktopLoginAutostartProviderState::Mismatched { found: found_exec };
    }

    if entry.hidden {
        return DesktopLoginAutostartProviderState::DisabledByOs;
    }

    DesktopLoginAutostartProviderState::Enabled
}

struct DesktopEntry {
    exec: Option<String>,
    hidden: bool,
}

fn parse_desktop_entry(content: &str) -> Option<DesktopEntry> {
    let mut in_desktop_entry = false;
    let mut seen_desktop_entry = false;
    let mut type_is_application = false;
    let mut exec = None;
    let mut hidden = false;

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        if line.starts_with('[') && line.ends_with(']') {
            in_desktop_entry = line == "[Desktop Entry]";
            seen_desktop_entry |= in_desktop_entry;
            continue;
        }

        if !in_desktop_entry {
            continue;
        }

        let (key, value) = line.split_once('=')?;
        match key.trim() {
            "Type" => type_is_application = value.trim() == "Application",
            "Exec" => exec = Some(value.trim().to_string()),
            "Hidden" => hidden = value.trim().eq_ignore_ascii_case("true"),
            _ => {}
        }
    }

    if seen_desktop_entry && type_is_application {
        Some(DesktopEntry { exec, hidden })
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::platform::desktop_login_autostart::descriptor::DesktopLoginAutostartDescriptor;
    use crate::platform::desktop_login_autostart::provider::DesktopLoginAutostartProviderState;

    fn descriptor(path: &str) -> DesktopLoginAutostartDescriptor {
        DesktopLoginAutostartDescriptor::from_executable_path(PathBuf::from(path))
    }

    #[test]
    fn desktop_entry_exec_round_trips_special_chars() {
        let descriptor = DesktopLoginAutostartDescriptor {
            app_id: "org.lianyin.app".to_string(),
            app_name: "涟音".to_string(),
            executable_path: PathBuf::from("/opt/Lian Yin/%bin\\li\"an`yin"),
            args: vec![
                "--from-autostart".to_string(),
                "--start-hidden".to_string(),
                "space value".to_string(),
                "percent%value".to_string(),
                r#"quote"value"#.to_string(),
                r#"slash\value"#.to_string(),
                "dollar$value".to_string(),
                "hash#value".to_string(),
                "tick`value".to_string(),
            ],
        };

        let exec = render_exec(&descriptor);
        assert_eq!(
            parse_exec_to_argv(&exec).expect("parse exec"),
            expected_argv(&descriptor)
        );
    }

    #[test]
    fn desktop_entry_exec_uses_spec_backslash_escaping() {
        let descriptor = DesktopLoginAutostartDescriptor {
            app_id: "org.lianyin.app".to_string(),
            app_name: "涟音".to_string(),
            executable_path: PathBuf::from(r"/opt/slash\bin"),
            args: vec![r#"quote"value"#.to_string(), "dollar$value".to_string()],
        };

        assert_eq!(
            render_exec(&descriptor),
            r#""/opt/slash\\\\bin" "quote\\"value" "dollar\\$value""#
        );
    }

    #[test]
    fn hidden_true_is_disabled_by_os_when_exec_matches() {
        let entry = render_desktop_entry(&descriptor("/opt/lianyin")).replace("Hidden=false", "Hidden=true");

        assert_eq!(
            parse_desktop_entry_state_with_exists(&entry, &descriptor("/opt/lianyin"), |_| true),
            DesktopLoginAutostartProviderState::DisabledByOs
        );
    }

    #[test]
    fn missing_exec_returns_broken() {
        let entry = render_desktop_entry(&descriptor("/missing/lianyin"));

        assert_eq!(
            parse_desktop_entry_state_with_exists(&entry, &descriptor("/missing/lianyin"), |_| false),
            DesktopLoginAutostartProviderState::Broken {
                found: render_exec(&descriptor("/missing/lianyin"))
            }
        );
    }

    #[test]
    fn exec_mismatch_returns_found_exec() {
        let entry = render_desktop_entry(&descriptor("/old/lianyin"));

        match parse_desktop_entry_state_with_exists(&entry, &descriptor("/new/lianyin"), |_| true) {
            DesktopLoginAutostartProviderState::Mismatched { found } => {
                assert_eq!(found, render_exec(&descriptor("/old/lianyin")));
            }
            other => panic!("expected mismatched state, got {other:?}"),
        }
    }

    #[test]
    fn unquoted_exec_mismatch_returns_found_exec() {
        let entry = "[Desktop Entry]\nType=Application\nName=Old\nExec=/old/lianyin --from-autostart --start-hidden\nTerminal=false\nHidden=false\n";

        match parse_desktop_entry_state_with_exists(entry, &descriptor("/new/lianyin"), |_| true) {
            DesktopLoginAutostartProviderState::Mismatched { found } => {
                assert_eq!(found, "/old/lianyin --from-autostart --start-hidden");
            }
            other => panic!("expected mismatched state, got {other:?}"),
        }
    }
}
