use std::path::Path;

use anyhow::Result;
use lianyin_share::structs::invoke::{DesktopLoginAutostartActualState, DesktopLoginAutostartUnknownReason};
use tracing::warn;

use super::descriptor::DesktopLoginAutostartDescriptor;
use super::error::DesktopLoginAutostartError;
use super::provider::{DesktopLoginAutostartProvider, DesktopLoginAutostartProviderState};

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const STARTUP_APPROVED_RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
const WINDOWS_MAX_RUN_COMMAND_CHARS: usize = 260;
#[cfg(target_os = "windows")]
const STARTUP_APPROVED_ENABLED_BYTES: [u8; 12] = [0x02, 0x00, 0x00, 0x00, 0, 0, 0, 0, 0, 0, 0, 0];
const STARTUP_APPROVED_ENABLED_DWORD: [u8; 4] = [0x02, 0x00, 0x00, 0x00];
const STARTUP_APPROVED_DISABLED_DWORD: [u8; 4] = [0x03, 0x00, 0x00, 0x00];
#[cfg(target_os = "windows")]
const HRESULT_ERROR_FILE_NOT_FOUND: i32 = -2147024894;
#[cfg(target_os = "windows")]
const HRESULT_ERROR_PATH_NOT_FOUND: i32 = -2147024893;

pub(crate) struct WindowsDesktopLoginAutostartProvider {
    descriptor: DesktopLoginAutostartDescriptor,
}

impl WindowsDesktopLoginAutostartProvider {
    pub(crate) fn new(descriptor: DesktopLoginAutostartDescriptor) -> Self {
        Self { descriptor }
    }
}

impl DesktopLoginAutostartProvider for WindowsDesktopLoginAutostartProvider {
    #[tracing::instrument(skip_all, fields(app_id = %self.descriptor.app_id, platform = "windows", run_key = RUN_KEY))]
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
        validate_run_command_len(&self.descriptor)?;

        write_run_value(&self.descriptor)?;
        if let Err(error) = write_startup_approved_enabled(&self.descriptor.app_id) {
            warn!(
                error = %error,
                recoverable = true,
                startup_approved_key = STARTUP_APPROVED_RUN_KEY,
                app_id = %self.descriptor.app_id,
                "Failed to write Windows StartupApproved enabled bytes"
            );
        }

        let state = self.read_state()?;
        if state == DesktopLoginAutostartProviderState::Enabled {
            return Ok(());
        }

        Err(DesktopLoginAutostartError::VerificationMismatch {
            desired: true,
            actual: provider_state_to_actual_for_error(state),
        }
        .into())
    }

    #[tracing::instrument(skip_all, fields(app_id = %self.descriptor.app_id, platform = "windows", run_key = RUN_KEY))]
    fn disable(&self) -> Result<()> {
        remove_run_value(&self.descriptor.app_id)
    }

    #[tracing::instrument(skip_all, fields(app_id = %self.descriptor.app_id, platform = "windows", run_key = RUN_KEY))]
    fn read_state(&self) -> Result<DesktopLoginAutostartProviderState> {
        let command_state = read_run_value(&self.descriptor.app_id)?;
        if command_state.invalid_type {
            return Ok(DesktopLoginAutostartProviderState::Unknown(
                DesktopLoginAutostartUnknownReason::InvalidOsEntry,
            ));
        }
        let Some(command) = command_state.command else {
            return Ok(DesktopLoginAutostartProviderState::Disabled);
        };
        let local_state = parse_run_command_state_with_exists(&command, &self.descriptor, false, |path| path.exists());
        match local_state {
            DesktopLoginAutostartProviderState::Enabled => {}
            other => return Ok(other),
        }

        match read_startup_approved_state(&self.descriptor.app_id)? {
            StartupApprovedState::MissingOrEnabled => Ok(DesktopLoginAutostartProviderState::Enabled),
            StartupApprovedState::Disabled => Ok(DesktopLoginAutostartProviderState::DisabledByOs),
            StartupApprovedState::Invalid => Ok(DesktopLoginAutostartProviderState::Unknown(
                DesktopLoginAutostartUnknownReason::InvalidOsEntry,
            )),
        }
    }

    fn can_modify(&self) -> bool {
        self.descriptor.validation_unknown_reason().is_none() && validate_run_command_len(&self.descriptor).is_ok()
    }

    fn modification_unavailable_reason(&self) -> DesktopLoginAutostartUnknownReason {
        if validate_run_command_len(&self.descriptor).is_err() {
            return DesktopLoginAutostartUnknownReason::CommandLineTooLong;
        }

        self.descriptor
            .validation_unknown_reason()
            .unwrap_or(DesktopLoginAutostartUnknownReason::UnsupportedPackageLayout)
    }
}

fn provider_state_to_actual_for_error(state: DesktopLoginAutostartProviderState) -> DesktopLoginAutostartActualState {
    match state {
        DesktopLoginAutostartProviderState::Enabled => DesktopLoginAutostartActualState::Enabled,
        DesktopLoginAutostartProviderState::Disabled => DesktopLoginAutostartActualState::Disabled,
        DesktopLoginAutostartProviderState::DisabledByOs => DesktopLoginAutostartActualState::DisabledByOs,
        DesktopLoginAutostartProviderState::Mismatched { found } => {
            DesktopLoginAutostartActualState::Mismatched { found }
        }
        DesktopLoginAutostartProviderState::Broken { found } => DesktopLoginAutostartActualState::Broken { found },
        DesktopLoginAutostartProviderState::Unknown(reason) => DesktopLoginAutostartActualState::Unknown(reason),
    }
}

fn render_run_command(descriptor: &DesktopLoginAutostartDescriptor) -> String {
    let mut parts = Vec::with_capacity(1 + descriptor.args.len());
    parts.push(quote_windows_arg(&descriptor.executable_path.to_string_lossy()));
    parts.extend(descriptor.args.iter().map(|arg| quote_windows_arg(arg)));
    parts.join(" ")
}

fn validate_run_command_len(descriptor: &DesktopLoginAutostartDescriptor) -> Result<()> {
    let command = render_run_command(descriptor);
    if command.chars().count() > WINDOWS_MAX_RUN_COMMAND_CHARS {
        anyhow::bail!("windows Run command line is too long");
    }
    Ok(())
}

fn quote_windows_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.chars().any(|ch| ch.is_ascii_whitespace() || ch == '"') {
        return arg.to_string();
    }

    let mut quoted = String::with_capacity(arg.len() + 2);
    quoted.push('"');
    let mut backslashes = 0;

    for ch in arg.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                quoted.push_str(&"\\".repeat(backslashes * 2 + 1));
                quoted.push('"');
                backslashes = 0;
            }
            _ => {
                quoted.push_str(&"\\".repeat(backslashes));
                backslashes = 0;
                quoted.push(ch);
            }
        }
    }

    quoted.push_str(&"\\".repeat(backslashes * 2));
    quoted.push('"');
    quoted
}

fn parse_run_command_state_with_exists(
    command: &str,
    descriptor: &DesktopLoginAutostartDescriptor,
    startup_approved_disabled: bool,
    executable_exists: impl Fn(&Path) -> bool,
) -> DesktopLoginAutostartProviderState {
    let Ok(found_argv) = parse_windows_command_line(command) else {
        return DesktopLoginAutostartProviderState::Unknown(DesktopLoginAutostartUnknownReason::InvalidOsEntry);
    };
    let Some(found_executable) = found_argv.first() else {
        return DesktopLoginAutostartProviderState::Unknown(DesktopLoginAutostartUnknownReason::InvalidOsEntry);
    };

    if !executable_exists(Path::new(found_executable)) {
        return DesktopLoginAutostartProviderState::Broken {
            found: found_executable.clone(),
        };
    }

    if found_argv != expected_argv(descriptor) {
        return DesktopLoginAutostartProviderState::Mismatched {
            found: command.to_string(),
        };
    }

    if startup_approved_disabled {
        return DesktopLoginAutostartProviderState::DisabledByOs;
    }

    DesktopLoginAutostartProviderState::Enabled
}

fn parse_windows_command_line(command: &str) -> Result<Vec<String>> {
    let mut argv = Vec::new();
    let mut chars = command.chars().peekable();

    loop {
        while matches!(chars.peek(), Some(ch) if ch.is_ascii_whitespace()) {
            chars.next();
        }
        if chars.peek().is_none() {
            break;
        }

        let mut arg = String::new();
        let mut in_quotes = false;
        let mut backslashes = 0;

        while let Some(ch) = chars.next() {
            match ch {
                '\\' => backslashes += 1,
                '"' => {
                    arg.push_str(&"\\".repeat(backslashes / 2));
                    if backslashes % 2 == 0 {
                        in_quotes = !in_quotes;
                    } else {
                        arg.push('"');
                    }
                    backslashes = 0;
                }
                _ if ch.is_ascii_whitespace() && !in_quotes => {
                    arg.push_str(&"\\".repeat(backslashes));
                    backslashes = 0;
                    break;
                }
                _ => {
                    arg.push_str(&"\\".repeat(backslashes));
                    backslashes = 0;
                    arg.push(ch);
                }
            }
        }

        if in_quotes {
            anyhow::bail!("unterminated quoted Windows command-line argument");
        }
        arg.push_str(&"\\".repeat(backslashes));
        argv.push(arg);
    }

    Ok(argv)
}

fn expected_argv(descriptor: &DesktopLoginAutostartDescriptor) -> Vec<String> {
    let mut argv = Vec::with_capacity(descriptor.args.len() + 1);
    argv.push(descriptor.executable_path.to_string_lossy().into_owned());
    argv.extend(descriptor.args.iter().cloned());
    argv
}

fn startup_approved_is_disabled(bytes: Option<&[u8]>) -> bool {
    startup_approved_state(bytes) == StartupApprovedState::Disabled
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StartupApprovedState {
    MissingOrEnabled,
    Disabled,
    Invalid,
}

fn startup_approved_state(bytes: Option<&[u8]>) -> StartupApprovedState {
    match bytes {
        None => StartupApprovedState::MissingOrEnabled,
        Some(bytes) if bytes.starts_with(&STARTUP_APPROVED_ENABLED_DWORD) => StartupApprovedState::MissingOrEnabled,
        Some(bytes) if bytes.starts_with(&STARTUP_APPROVED_DISABLED_DWORD) => StartupApprovedState::Disabled,
        Some(_) => StartupApprovedState::Invalid,
    }
}

#[cfg(target_os = "windows")]
fn write_run_value(descriptor: &DesktopLoginAutostartDescriptor) -> Result<()> {
    use anyhow::Context;
    use windows_registry::CURRENT_USER;

    let key = CURRENT_USER.create(RUN_KEY).context("open Windows Run registry key")?;
    key.set_string(&descriptor.app_id, render_run_command(descriptor))
        .with_context(|| format!("write Windows Run value {}", descriptor.app_id))
}

#[cfg(not(target_os = "windows"))]
fn write_run_value(_descriptor: &DesktopLoginAutostartDescriptor) -> Result<()> {
    anyhow::bail!("windows desktop autostart provider is unsupported on this platform")
}

#[cfg(target_os = "windows")]
fn remove_run_value(app_id: &str) -> Result<()> {
    use anyhow::Context;
    use windows_registry::CURRENT_USER;

    let key = match CURRENT_USER.open(RUN_KEY) {
        Ok(key) => key,
        Err(error)
            if matches!(
                error.code().0,
                HRESULT_ERROR_FILE_NOT_FOUND | HRESULT_ERROR_PATH_NOT_FOUND
            ) =>
        {
            return Ok(());
        }
        Err(error) => return Err(error).context("open Windows Run registry key"),
    };
    match key.remove_value(app_id) {
        Ok(()) => Ok(()),
        Err(error)
            if matches!(
                error.code().0,
                HRESULT_ERROR_FILE_NOT_FOUND | HRESULT_ERROR_PATH_NOT_FOUND
            ) =>
        {
            Ok(())
        }
        Err(error) => {
            warn!(error = %error, recoverable = true, app_id, run_key = RUN_KEY, "Failed to remove Windows Run value");
            Err(error).with_context(|| format!("remove Windows Run value {app_id}"))
        }
    }
}

#[cfg(not(target_os = "windows"))]
fn remove_run_value(_app_id: &str) -> Result<()> {
    anyhow::bail!("windows desktop autostart provider is unsupported on this platform")
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct WindowsRunValue {
    command: Option<String>,
    invalid_type: bool,
}

#[cfg(target_os = "windows")]
fn read_run_value(app_id: &str) -> Result<WindowsRunValue> {
    use anyhow::Context;
    use windows_registry::{CURRENT_USER, Type};

    let key = match CURRENT_USER.open(RUN_KEY) {
        Ok(key) => key,
        Err(error)
            if matches!(
                error.code().0,
                HRESULT_ERROR_FILE_NOT_FOUND | HRESULT_ERROR_PATH_NOT_FOUND
            ) =>
        {
            return Ok(WindowsRunValue {
                command: None,
                invalid_type: false,
            });
        }
        Err(error) => return Err(error).context("open Windows Run registry key"),
    };
    let Some((_, value)) = key
        .values()
        .context("enumerate Windows Run values")?
        .find(|(name, _)| name == app_id)
    else {
        return Ok(WindowsRunValue {
            command: None,
            invalid_type: false,
        });
    };

    if !matches!(value.ty(), Type::String | Type::ExpandString) {
        return Ok(WindowsRunValue {
            command: None,
            invalid_type: true,
        });
    }

    match String::try_from(value) {
        Ok(command) => Ok(WindowsRunValue {
            command: Some(command),
            invalid_type: false,
        }),
        Err(_) => Ok(WindowsRunValue {
            command: None,
            invalid_type: true,
        }),
    }
}

#[cfg(not(target_os = "windows"))]
fn read_run_value(_app_id: &str) -> Result<WindowsRunValue> {
    Ok(WindowsRunValue {
        command: None,
        invalid_type: false,
    })
}

#[cfg(target_os = "windows")]
fn write_startup_approved_enabled(app_id: &str) -> Result<()> {
    use anyhow::Context;
    use windows_registry::{CURRENT_USER, Type};

    let key = CURRENT_USER
        .create(STARTUP_APPROVED_RUN_KEY)
        .context("open Windows StartupApproved Run registry key")?;
    key.set_bytes(app_id, Type::Bytes, &STARTUP_APPROVED_ENABLED_BYTES)
        .with_context(|| format!("write Windows StartupApproved value {app_id}"))
}

#[cfg(not(target_os = "windows"))]
fn write_startup_approved_enabled(_app_id: &str) -> Result<()> {
    anyhow::bail!("windows desktop autostart provider is unsupported on this platform")
}

#[cfg(target_os = "windows")]
fn read_startup_approved_state(app_id: &str) -> Result<StartupApprovedState> {
    use anyhow::Context;
    use windows_registry::{CURRENT_USER, Type};

    let key = match CURRENT_USER.open(STARTUP_APPROVED_RUN_KEY) {
        Ok(key) => key,
        Err(error)
            if matches!(
                error.code().0,
                HRESULT_ERROR_FILE_NOT_FOUND | HRESULT_ERROR_PATH_NOT_FOUND
            ) =>
        {
            return Ok(StartupApprovedState::MissingOrEnabled);
        }
        Err(error) => return Err(error).context("open Windows StartupApproved Run registry key"),
    };
    let Some((_, value)) = key
        .values()
        .context("enumerate Windows StartupApproved Run values")?
        .find(|(name, _)| name == app_id)
    else {
        return Ok(StartupApprovedState::MissingOrEnabled);
    };
    if value.ty() != Type::Bytes {
        return Ok(StartupApprovedState::Invalid);
    }
    Ok(startup_approved_state(Some(value.as_ref())))
}

#[cfg(not(target_os = "windows"))]
fn read_startup_approved_state(_app_id: &str) -> Result<StartupApprovedState> {
    Ok(StartupApprovedState::MissingOrEnabled)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::platform::desktop_login_autostart::descriptor::DesktopLoginAutostartDescriptor;

    #[test]
    fn windows_command_line_quotes_path_and_args() {
        let descriptor = DesktopLoginAutostartDescriptor::from_executable_path(PathBuf::from(
            r"C:\Program Files\LianYin\lianyin.exe",
        ));

        assert_eq!(
            render_run_command(&descriptor),
            r#""C:\Program Files\LianYin\lianyin.exe" --from-autostart --start-hidden"#
        );
    }

    #[test]
    fn command_line_too_long_is_rejected() {
        let path = format!(r"C:\{}\lianyin.exe", "x".repeat(270));
        let descriptor = DesktopLoginAutostartDescriptor::from_executable_path(PathBuf::from(path));

        assert!(validate_run_command_len(&descriptor).is_err());
    }

    #[test]
    fn missing_run_command_executable_returns_broken() {
        let descriptor =
            DesktopLoginAutostartDescriptor::from_executable_path(PathBuf::from(r"C:\Missing\lianyin.exe"));
        let command = render_run_command(&descriptor);

        assert_eq!(
            parse_run_command_state_with_exists(&command, &descriptor, false, |_| false),
            DesktopLoginAutostartProviderState::Broken {
                found: r"C:\Missing\lianyin.exe".to_string()
            }
        );
    }

    #[test]
    fn startup_approved_disabled_prefix_is_disabled() {
        let disabled = [0x03, 0x00, 0x00, 0x00, 0, 0, 0, 0, 0, 0, 0, 0];

        assert!(startup_approved_is_disabled(Some(&disabled)));
    }

    #[test]
    fn startup_approved_enabled_or_missing_is_not_disabled() {
        let enabled = [0x02, 0x00, 0x00, 0x00, 0, 0, 0, 0, 0, 0, 0, 0];

        assert!(!startup_approved_is_disabled(Some(&enabled)));
        assert!(!startup_approved_is_disabled(None));
    }

    #[test]
    fn startup_approved_unknown_existing_bytes_are_invalid() {
        let unknown = [0x04, 0x00, 0x00, 0x00, 0, 0, 0, 0];

        assert_eq!(startup_approved_state(Some(&unknown)), StartupApprovedState::Invalid);
    }
}
