use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use lianyin_share::structs::invoke::DesktopLoginAutostartUnknownReason;

pub(crate) const APP_ID: &str = "org.lianyin.app";
pub(crate) const APP_NAME: &str = "涟音";
pub(crate) const AUTOSTART_ARGS: [&str; 2] = ["--from-autostart", "--start-hidden"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DesktopLoginAutostartDescriptor {
    pub app_id: String,
    pub app_name: String,
    pub executable_path: PathBuf,
    pub args: Vec<String>,
}

impl DesktopLoginAutostartDescriptor {
    pub(crate) fn from_executable_path(executable_path: PathBuf) -> Self {
        Self {
            app_id: APP_ID.to_string(),
            app_name: APP_NAME.to_string(),
            executable_path,
            args: AUTOSTART_ARGS.iter().map(|arg| (*arg).to_string()).collect(),
        }
    }

    pub(crate) fn validation_unknown_reason(&self) -> Option<DesktopLoginAutostartUnknownReason> {
        if !self.executable_path.is_absolute() {
            return Some(DesktopLoginAutostartUnknownReason::MissingExecutablePath);
        }

        match self.executable_path.try_exists() {
            Ok(false) => Some(DesktopLoginAutostartUnknownReason::MissingExecutablePath),
            Ok(true) => match self.executable_path.metadata() {
                Ok(metadata) if metadata.is_file() => None,
                Ok(_) => Some(DesktopLoginAutostartUnknownReason::InvalidOsEntry),
                Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                    Some(DesktopLoginAutostartUnknownReason::PermissionDenied)
                }
                Err(_) => Some(DesktopLoginAutostartUnknownReason::ReadFailed),
            },
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                Some(DesktopLoginAutostartUnknownReason::PermissionDenied)
            }
            Err(_) => Some(DesktopLoginAutostartUnknownReason::ReadFailed),
        }
    }
}

pub(crate) fn resolve_default_descriptor() -> Result<DesktopLoginAutostartDescriptor> {
    let current_exe = std::env::current_exe().context("resolve current executable path")?;
    let appimage = std::env::var_os("APPIMAGE").map(PathBuf::from);
    Ok(DesktopLoginAutostartDescriptor::from_executable_path(
        resolve_executable_path_from_inputs(&current_exe, appimage.as_deref()),
    ))
}

pub(crate) fn resolve_executable_path_from_inputs(current_exe: &Path, appimage: Option<&Path>) -> PathBuf {
    #[cfg(target_os = "linux")]
    if let Some(appimage) = appimage {
        return appimage.to_path_buf();
    }

    let _ = appimage;
    current_exe.to_path_buf()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    #[test]
    fn descriptor_contains_stable_ids_and_autostart_args() {
        let descriptor = DesktopLoginAutostartDescriptor::from_executable_path(PathBuf::from("/tmp/lianyin"));

        assert_eq!(descriptor.app_id, "org.lianyin.app");
        assert_eq!(descriptor.app_name, "涟音");
        assert_eq!(descriptor.args, vec!["--from-autostart", "--start-hidden"]);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn resolver_prefers_appimage_outer_path_on_linux_packaging() {
        let current_exe = PathBuf::from("/tmp/.mount-lianyin/usr/bin/lianyin");
        let appimage = Some(PathBuf::from("/opt/LianYin.AppImage"));

        assert_eq!(
            resolve_executable_path_from_inputs(&current_exe, appimage.as_deref()),
            PathBuf::from("/opt/LianYin.AppImage")
        );
    }

    #[test]
    #[cfg(not(target_os = "linux"))]
    fn resolver_prefers_appimage_outer_path_on_linux_packaging() {
        let current_exe = PathBuf::from("/tmp/.mount-lianyin/usr/bin/lianyin");
        let appimage = Some(PathBuf::from("/opt/LianYin.AppImage"));

        assert_eq!(
            resolve_executable_path_from_inputs(&current_exe, appimage.as_deref()),
            current_exe
        );
    }

    #[test]
    fn resolver_uses_current_exe_without_appimage() {
        let current_exe = PathBuf::from("/tmp/debug/lianyin");

        assert_eq!(resolve_executable_path_from_inputs(&current_exe, None), current_exe);
    }

    #[test]
    fn descriptor_validation_rejects_relative_path() {
        let descriptor = DesktopLoginAutostartDescriptor::from_executable_path(PathBuf::from("lianyin"));

        assert_eq!(
            descriptor.validation_unknown_reason(),
            Some(DesktopLoginAutostartUnknownReason::MissingExecutablePath)
        );
    }

    #[test]
    fn descriptor_validation_rejects_directory_path() {
        let temp = tempfile::tempdir().expect("temp dir");
        let descriptor = DesktopLoginAutostartDescriptor::from_executable_path(temp.path().to_path_buf());

        assert_eq!(
            descriptor.validation_unknown_reason(),
            Some(DesktopLoginAutostartUnknownReason::InvalidOsEntry)
        );
    }
}
