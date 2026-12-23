use std::fs::{self, File};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};
use lianyin_share::structs::invoke::DesktopLoginAutostartUnknownReason;
use plist::{Dictionary, Value};
use tracing::warn;

use super::descriptor::DesktopLoginAutostartDescriptor;
use super::provider::{DesktopLoginAutostartProvider, DesktopLoginAutostartProviderState};

pub(crate) struct MacosDesktopLoginAutostartProvider {
    descriptor: DesktopLoginAutostartDescriptor,
}

impl MacosDesktopLoginAutostartProvider {
    pub(crate) fn new(descriptor: DesktopLoginAutostartDescriptor) -> Self {
        Self { descriptor }
    }

    fn plist_path(&self) -> Result<PathBuf> {
        let home_dir = dirs::home_dir().context("resolve home directory for LaunchAgents")?;
        Ok(home_dir
            .join("Library")
            .join("LaunchAgents")
            .join(format!("{}.plist", self.descriptor.app_id)))
    }
}

impl DesktopLoginAutostartProvider for MacosDesktopLoginAutostartProvider {
    #[tracing::instrument(skip_all, fields(app_id = %self.descriptor.app_id, platform = "macos", launch_agent_path = tracing::field::Empty))]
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

        let path = self.plist_path()?;
        record_launch_agent_path(&path);
        if let Some(parent) = path.parent() {
            if let Err(error) = fs::create_dir_all(parent) {
                warn!(error = %error, recoverable = true, path = %parent.display(), "Failed to create macOS LaunchAgents directory");
                return Err(error).with_context(|| format!("create LaunchAgents dir {}", parent.display()));
            }
        }

        let plist = render_launch_agent_plist_value(&self.descriptor);
        if let Err(error) = plist.to_file_xml(&path) {
            warn!(error = %error, recoverable = true, path = %path.display(), "Failed to write macOS LaunchAgent plist");
            return Err(error).with_context(|| format!("write LaunchAgent plist {}", path.display()));
        }

        let uid = current_uid();
        if let Err(error) = run_launchctl_enable(uid, &self.descriptor.app_id) {
            warn!(error = %error, recoverable = true, uid, app_id = %self.descriptor.app_id, "Failed to enable macOS LaunchAgent service");
            return Err(error);
        }

        Ok(())
    }

    #[tracing::instrument(skip_all, fields(app_id = %self.descriptor.app_id, platform = "macos", launch_agent_path = tracing::field::Empty))]
    fn disable(&self) -> Result<()> {
        let path = self.plist_path()?;
        record_launch_agent_path(&path);

        let uid = current_uid();
        if let Err(error) = run_launchctl_bootout(uid, &path) {
            warn!(error = %error, recoverable = true, uid, path = %path.display(), "Failed to bootout macOS LaunchAgent service");
        }

        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(error) => {
                warn!(error = %error, recoverable = true, path = %path.display(), "Failed to remove macOS LaunchAgent plist");
                Err(error).with_context(|| format!("remove LaunchAgent plist {}", path.display()))
            }
        }
    }

    #[tracing::instrument(skip_all, fields(app_id = %self.descriptor.app_id, platform = "macos", launch_agent_path = tracing::field::Empty))]
    fn read_state(&self) -> Result<DesktopLoginAutostartProviderState> {
        let path = self.plist_path()?;
        record_launch_agent_path(&path);

        let file = match File::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                return Ok(DesktopLoginAutostartProviderState::Disabled);
            }
            Err(error) => {
                warn!(error = %error, recoverable = true, path = %path.display(), "Failed to open macOS LaunchAgent plist");
                return Err(error).with_context(|| format!("open LaunchAgent plist {}", path.display()));
            }
        };

        let plist = match Value::from_reader(file) {
            Ok(plist) => plist,
            Err(error) => {
                warn!(error = %error, recoverable = true, path = %path.display(), "Failed to parse macOS LaunchAgent plist");
                return Ok(DesktopLoginAutostartProviderState::Unknown(
                    DesktopLoginAutostartUnknownReason::InvalidOsEntry,
                ));
            }
        };

        let local_state = parse_launch_agent_state_with_exists(&plist, &self.descriptor, None, |path| path.exists());
        match local_state {
            DesktopLoginAutostartProviderState::Enabled => {}
            other => return Ok(other),
        }

        let uid = current_uid();
        let launchctl_disabled = match read_launchctl_disabled(uid, &self.descriptor.app_id) {
            Ok(LaunchctlDisabledState::Missing) => None,
            Ok(LaunchctlDisabledState::Enabled) => Some(false),
            Ok(LaunchctlDisabledState::Disabled) => Some(true),
            Ok(LaunchctlDisabledState::Invalid) => {
                return Ok(DesktopLoginAutostartProviderState::Unknown(
                    DesktopLoginAutostartUnknownReason::InvalidOsEntry,
                ));
            }
            Err(error) => {
                warn!(error = %error, recoverable = true, uid, app_id = %self.descriptor.app_id, "Failed to read macOS LaunchAgent disabled override");
                return Ok(DesktopLoginAutostartProviderState::Unknown(
                    DesktopLoginAutostartUnknownReason::ReadFailed,
                ));
            }
        };

        Ok(parse_launch_agent_state_with_exists(
            &plist,
            &self.descriptor,
            launchctl_disabled,
            |path| path.exists(),
        ))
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

fn record_launch_agent_path(path: &Path) {
    tracing::Span::current().record("launch_agent_path", tracing::field::display(path.display()));
}

fn render_launch_agent_plist_value(descriptor: &DesktopLoginAutostartDescriptor) -> Value {
    let mut dictionary = Dictionary::new();
    dictionary.insert("Label".into(), Value::String(descriptor.app_id.clone()));
    dictionary.insert(
        "ProgramArguments".into(),
        Value::Array(expected_argv(descriptor).into_iter().map(Value::String).collect()),
    );
    dictionary.insert("RunAtLoad".into(), Value::Boolean(true));
    Value::Dictionary(dictionary)
}

fn expected_argv(descriptor: &DesktopLoginAutostartDescriptor) -> Vec<String> {
    let mut argv = Vec::with_capacity(descriptor.args.len() + 1);
    argv.push(descriptor.executable_path.to_string_lossy().into_owned());
    argv.extend(descriptor.args.iter().cloned());
    argv
}

fn parse_launch_agent_state_with_exists(
    value: &Value,
    descriptor: &DesktopLoginAutostartDescriptor,
    launchctl_disabled: Option<bool>,
    executable_exists: impl Fn(&Path) -> bool,
) -> DesktopLoginAutostartProviderState {
    let Some(dictionary) = value.as_dictionary() else {
        return DesktopLoginAutostartProviderState::Unknown(DesktopLoginAutostartUnknownReason::InvalidOsEntry);
    };

    let label = dictionary.get("Label").and_then(Value::as_string);
    let Some(arguments) = dictionary.get("ProgramArguments").and_then(Value::as_array) else {
        return DesktopLoginAutostartProviderState::Unknown(DesktopLoginAutostartUnknownReason::InvalidOsEntry);
    };

    let Some(found_argv) = arguments.iter().map(Value::as_string).collect::<Option<Vec<_>>>() else {
        return DesktopLoginAutostartProviderState::Unknown(DesktopLoginAutostartUnknownReason::InvalidOsEntry);
    };
    let Some(found_executable) = found_argv.first() else {
        return DesktopLoginAutostartProviderState::Unknown(DesktopLoginAutostartUnknownReason::InvalidOsEntry);
    };

    if !executable_exists(Path::new(found_executable)) {
        return DesktopLoginAutostartProviderState::Broken {
            found: (*found_executable).to_string(),
        };
    }

    let expected_argv = expected_argv(descriptor);
    if label != Some(descriptor.app_id.as_str()) || found_argv != expected_argv {
        return DesktopLoginAutostartProviderState::Mismatched {
            found: found_argv.join(" "),
        };
    }

    let plist_disabled = dictionary.get("Disabled").and_then(Value::as_boolean).unwrap_or(false);
    if plist_disabled || launchctl_disabled.unwrap_or(false) {
        return DesktopLoginAutostartProviderState::DisabledByOs;
    }

    DesktopLoginAutostartProviderState::Enabled
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LaunchctlDisabledState {
    Missing,
    Enabled,
    Disabled,
    Invalid,
}

fn parse_launchctl_disabled_output(output: &str, label: &str) -> LaunchctlDisabledState {
    for raw_line in output.lines() {
        let line = raw_line.trim();
        let Some((raw_label, raw_value)) = line.split_once("=>") else {
            continue;
        };
        let Some(parsed_label) = raw_label
            .trim()
            .strip_prefix('"')
            .and_then(|label| label.strip_suffix('"'))
        else {
            continue;
        };
        if parsed_label != label {
            continue;
        }

        return match raw_value.trim().trim_end_matches(';') {
            "true" => LaunchctlDisabledState::Disabled,
            "false" => LaunchctlDisabledState::Enabled,
            _ => LaunchctlDisabledState::Invalid,
        };
    }

    LaunchctlDisabledState::Missing
}

fn launchctl_gui_domain_for_uid(uid: u32) -> String {
    format!("gui/{uid}")
}

fn launchctl_service_target_for_uid(uid: u32, label: &str) -> String {
    format!("{}/{}", launchctl_gui_domain_for_uid(uid), label)
}

fn current_uid() -> u32 {
    // SAFETY: getuid has no preconditions and does not mutate Rust-managed memory.
    unsafe { libc::getuid() as u32 }
}

fn run_launchctl_enable(uid: u32, label: &str) -> Result<()> {
    let target = launchctl_service_target_for_uid(uid, label);
    let status = Command::new("launchctl")
        .arg("enable")
        .arg(&target)
        .status()
        .with_context(|| format!("run launchctl enable {target}"))?;

    if !status.success() {
        anyhow::bail!("launchctl enable {target} exited with {status}");
    }

    Ok(())
}

fn run_launchctl_bootout(uid: u32, path: &Path) -> Result<()> {
    let domain = launchctl_gui_domain_for_uid(uid);
    let status = Command::new("launchctl")
        .arg("bootout")
        .arg(&domain)
        .arg(path)
        .status()
        .with_context(|| format!("run launchctl bootout {} {}", domain, path.display()))?;

    if !status.success() {
        anyhow::bail!("launchctl bootout {} {} exited with {status}", domain, path.display());
    }

    Ok(())
}

fn read_launchctl_disabled(uid: u32, label: &str) -> Result<LaunchctlDisabledState> {
    let domain = launchctl_gui_domain_for_uid(uid);
    let output = Command::new("launchctl")
        .arg("print-disabled")
        .arg(&domain)
        .output()
        .with_context(|| format!("run launchctl print-disabled {domain}"))?;

    if !output.status.success() {
        anyhow::bail!("launchctl print-disabled {domain} exited with {}", output.status);
    }

    Ok(parse_launchctl_disabled_output(
        &String::from_utf8_lossy(&output.stdout),
        label,
    ))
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

    fn dictionary(plist: &plist::Value) -> &plist::Dictionary {
        plist.as_dictionary().expect("launch agent plist dictionary")
    }

    #[test]
    fn plist_program_arguments_match_descriptor() {
        let descriptor = DesktopLoginAutostartDescriptor {
            app_id: "org.lianyin.app".to_string(),
            app_name: "LianYin".to_string(),
            executable_path: PathBuf::from("/Applications/LianYin.app/Contents/MacOS/lianyin"),
            args: vec![
                "--from-autostart".to_string(),
                "--start-hidden".to_string(),
                "space value".to_string(),
            ],
        };

        let plist = render_launch_agent_plist_value(&descriptor);
        let dict = dictionary(&plist);
        let arguments = dict
            .get("ProgramArguments")
            .and_then(plist::Value::as_array)
            .expect("ProgramArguments array");
        let rendered = arguments
            .iter()
            .map(|value| value.as_string().expect("ProgramArguments string"))
            .collect::<Vec<_>>();

        assert_eq!(
            dict.get("Label").and_then(plist::Value::as_string),
            Some("org.lianyin.app")
        );
        assert_eq!(
            rendered,
            vec![
                "/Applications/LianYin.app/Contents/MacOS/lianyin",
                "--from-autostart",
                "--start-hidden",
                "space value",
            ]
        );
    }

    #[test]
    fn disabled_plist_returns_disabled_by_os() {
        let descriptor = descriptor("/Applications/LianYin.app/Contents/MacOS/lianyin");
        let mut plist = render_launch_agent_plist_value(&descriptor);
        plist
            .as_dictionary_mut()
            .expect("launch agent plist dictionary")
            .insert("Disabled".into(), plist::Value::Boolean(true));

        assert_eq!(
            parse_launch_agent_state_with_exists(&plist, &descriptor, None, |_| true),
            DesktopLoginAutostartProviderState::DisabledByOs
        );
    }

    #[test]
    fn missing_program_arguments_executable_returns_broken() {
        let descriptor = descriptor("/Applications/LianYin.app/Contents/MacOS/missing");
        let plist = render_launch_agent_plist_value(&descriptor);

        assert_eq!(
            parse_launch_agent_state_with_exists(&plist, &descriptor, None, |_| false),
            DesktopLoginAutostartProviderState::Broken {
                found: "/Applications/LianYin.app/Contents/MacOS/missing".to_string()
            }
        );
    }

    #[test]
    fn launchctl_disabled_override_returns_disabled_by_os() {
        let descriptor = descriptor("/Applications/LianYin.app/Contents/MacOS/lianyin");
        let plist = render_launch_agent_plist_value(&descriptor);

        assert_eq!(
            parse_launch_agent_state_with_exists(&plist, &descriptor, Some(true), |_| true),
            DesktopLoginAutostartProviderState::DisabledByOs
        );
    }

    #[test]
    fn launchctl_print_disabled_parser_reads_label_override() {
        let output = r#"
disabled services = {
    "com.apple.TextEdit" => false
    "org.lianyin.app" => true
}
"#;

        assert_eq!(
            parse_launchctl_disabled_output(output, "org.lianyin.app"),
            LaunchctlDisabledState::Disabled
        );
        assert_eq!(
            parse_launchctl_disabled_output(output, "com.apple.TextEdit"),
            LaunchctlDisabledState::Enabled
        );
        assert_eq!(
            parse_launchctl_disabled_output(output, "com.example.missing"),
            LaunchctlDisabledState::Missing
        );
    }

    #[test]
    fn launchctl_print_disabled_parser_rejects_invalid_target_value() {
        let output = r#"
disabled services = {
    "org.lianyin.app" => maybe
}
"#;

        assert!(matches!(
            parse_launchctl_disabled_output(output, "org.lianyin.app"),
            LaunchctlDisabledState::Invalid
        ));
    }

    #[test]
    fn launchctl_domain_uses_numeric_uid() {
        assert_eq!(launchctl_gui_domain_for_uid(501), "gui/501");
        assert_eq!(
            launchctl_service_target_for_uid(501, "org.lianyin.app"),
            "gui/501/org.lianyin.app"
        );
    }
}
