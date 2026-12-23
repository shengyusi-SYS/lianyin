use anyhow::Result;
use lianyin_share::structs::invoke::{
    DesktopLoginAutostartActualState, DesktopLoginAutostartStatus, DesktopLoginAutostartUnknownReason,
};

use crate::db::AppDb;

use super::descriptor::DesktopLoginAutostartDescriptor;
use super::descriptor::resolve_default_descriptor;
use super::error::DesktopLoginAutostartError;

pub(crate) trait DesktopLoginAutostartProvider: Send + Sync {
    fn enable(&self) -> Result<()>;
    fn disable(&self) -> Result<()>;
    fn read_state(&self) -> Result<DesktopLoginAutostartProviderState>;
    fn can_modify(&self) -> bool;

    fn modification_unavailable_reason(&self) -> DesktopLoginAutostartUnknownReason {
        DesktopLoginAutostartUnknownReason::UnsupportedPackageLayout
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DesktopLoginAutostartProviderState {
    Enabled,
    Disabled,
    DisabledByOs,
    Mismatched { found: String },
    Broken { found: String },
    Unknown(DesktopLoginAutostartUnknownReason),
}

pub(crate) fn provider_state_to_actual(state: DesktopLoginAutostartProviderState) -> DesktopLoginAutostartActualState {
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

pub(crate) fn status_from_provider_state(
    desired_enabled: bool,
    state: DesktopLoginAutostartProviderState,
    can_modify: bool,
) -> DesktopLoginAutostartStatus {
    DesktopLoginAutostartStatus {
        desired_enabled,
        actual_state: provider_state_to_actual(state),
        can_modify,
    }
}

pub(crate) fn get_desktop_login_autostart_status(db: &AppDb) -> Result<DesktopLoginAutostartStatus> {
    let settings = db.get_frontend_settings()?;
    let descriptor = match resolve_default_descriptor() {
        Ok(descriptor) => descriptor,
        Err(_) => {
            return Ok(status_from_provider_state(
                settings.desktop_login_autostart,
                DesktopLoginAutostartProviderState::Unknown(DesktopLoginAutostartUnknownReason::MissingExecutablePath),
                false,
            ));
        }
    };
    let descriptor_unknown_reason = descriptor.validation_unknown_reason();
    let provider = build_platform_provider(descriptor);
    get_desktop_login_autostart_status_with_provider_and_descriptor_reason(
        db,
        provider.as_ref(),
        descriptor_unknown_reason,
    )
}

#[cfg(test)]
pub(crate) fn get_desktop_login_autostart_status_with_provider(
    db: &AppDb,
    provider: &dyn DesktopLoginAutostartProvider,
) -> Result<DesktopLoginAutostartStatus> {
    get_desktop_login_autostart_status_with_provider_and_descriptor_reason(db, provider, None)
}

pub(crate) fn get_desktop_login_autostart_status_with_provider_and_descriptor_reason(
    db: &AppDb,
    provider: &dyn DesktopLoginAutostartProvider,
    descriptor_unknown_reason: Option<DesktopLoginAutostartUnknownReason>,
) -> Result<DesktopLoginAutostartStatus> {
    let settings = db.get_frontend_settings()?;
    let can_modify = descriptor_unknown_reason.is_none() && provider.can_modify();
    let state = provider
        .read_state()
        .unwrap_or(DesktopLoginAutostartProviderState::Unknown(
            DesktopLoginAutostartUnknownReason::ReadFailed,
        ));
    Ok(status_from_provider_state(
        settings.desktop_login_autostart,
        state,
        can_modify,
    ))
}

pub(crate) fn set_desktop_login_autostart(db: &AppDb, enabled: bool) -> Result<DesktopLoginAutostartStatus> {
    let descriptor = resolve_default_descriptor()?;
    if let Some(reason) = descriptor.validation_unknown_reason() {
        return Err(DesktopLoginAutostartError::UnsupportedModification { reason }.into());
    }
    let provider = build_platform_provider(descriptor);
    set_desktop_login_autostart_with_provider(db, enabled, provider.as_ref())
}

pub(crate) fn set_desktop_login_autostart_with_provider(
    db: &AppDb,
    enabled: bool,
    provider: &dyn DesktopLoginAutostartProvider,
) -> Result<DesktopLoginAutostartStatus> {
    if !provider.can_modify() {
        return Err(DesktopLoginAutostartError::UnsupportedModification {
            reason: provider.modification_unavailable_reason(),
        }
        .into());
    }

    if enabled {
        provider.enable()?;
    } else {
        provider.disable()?;
    }

    let state = provider.read_state()?;
    let actual = provider_state_to_actual(state.clone());
    let target_reached = matches!(
        (enabled, &actual),
        (true, DesktopLoginAutostartActualState::Enabled) | (false, DesktopLoginAutostartActualState::Disabled)
    );
    if !target_reached {
        return Err(DesktopLoginAutostartError::VerificationMismatch {
            desired: enabled,
            actual,
        }
        .into());
    }

    let settings = db.update_frontend_settings(|settings| {
        settings.desktop_login_autostart = enabled;
        Ok(())
    })?;

    Ok(status_from_provider_state(
        settings.desktop_login_autostart,
        state,
        provider.can_modify(),
    ))
}

pub(crate) fn build_platform_provider(
    descriptor: DesktopLoginAutostartDescriptor,
) -> Box<dyn DesktopLoginAutostartProvider + Send + Sync> {
    #[cfg(target_os = "linux")]
    return Box::new(super::linux::LinuxDesktopLoginAutostartProvider::new(descriptor));

    #[cfg(target_os = "macos")]
    return Box::new(super::macos::MacosDesktopLoginAutostartProvider::new(descriptor));

    #[cfg(target_os = "windows")]
    return Box::new(super::windows::WindowsDesktopLoginAutostartProvider::new(descriptor));

    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        let _ = descriptor;
        Box::new(UnsupportedDesktopLoginAutostartProvider)
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
struct UnsupportedDesktopLoginAutostartProvider;

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
impl DesktopLoginAutostartProvider for UnsupportedDesktopLoginAutostartProvider {
    #[tracing::instrument(skip_all, fields(platform = "unsupported"))]
    fn enable(&self) -> Result<()> {
        anyhow::bail!("desktop login autostart is unsupported on this platform")
    }

    #[tracing::instrument(skip_all, fields(platform = "unsupported"))]
    fn disable(&self) -> Result<()> {
        anyhow::bail!("desktop login autostart is unsupported on this platform")
    }

    #[tracing::instrument(skip_all, fields(platform = "unsupported"))]
    fn read_state(&self) -> Result<DesktopLoginAutostartProviderState> {
        Ok(DesktopLoginAutostartProviderState::Unknown(
            DesktopLoginAutostartUnknownReason::UnsupportedPlatform,
        ))
    }

    fn can_modify(&self) -> bool {
        false
    }

    fn modification_unavailable_reason(&self) -> DesktopLoginAutostartUnknownReason {
        DesktopLoginAutostartUnknownReason::UnsupportedPlatform
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use anyhow::Result;
    use lianyin_share::structs::invoke::DesktopLoginAutostartActualState;

    use super::*;

    #[derive(Clone)]
    struct FakeProvider {
        state: DesktopLoginAutostartProviderState,
        can_modify: bool,
        calls: Arc<Mutex<Vec<&'static str>>>,
        fail_enable: bool,
        fail_read: bool,
    }

    impl DesktopLoginAutostartProvider for FakeProvider {
        fn enable(&self) -> Result<()> {
            self.calls.lock().expect("calls lock").push("enable");
            if self.fail_enable {
                anyhow::bail!("enable failed");
            }
            Ok(())
        }

        fn disable(&self) -> Result<()> {
            self.calls.lock().expect("calls lock").push("disable");
            Ok(())
        }

        fn read_state(&self) -> Result<DesktopLoginAutostartProviderState> {
            self.calls.lock().expect("calls lock").push("read_state");
            if self.fail_read {
                anyhow::bail!("read failed");
            }
            Ok(self.state.clone())
        }

        fn can_modify(&self) -> bool {
            self.can_modify
        }
    }

    #[test]
    fn provider_state_maps_to_shared_actual_state() {
        assert_eq!(
            provider_state_to_actual(DesktopLoginAutostartProviderState::DisabledByOs),
            DesktopLoginAutostartActualState::DisabledByOs
        );
        assert_eq!(
            provider_state_to_actual(DesktopLoginAutostartProviderState::Broken {
                found: "/missing/lianyin".to_string()
            }),
            DesktopLoginAutostartActualState::Broken {
                found: "/missing/lianyin".to_string()
            }
        );
    }

    #[test]
    fn enable_writes_settings_only_after_enabled_readback() {
        let temp = tempfile::tempdir().expect("temp dir");
        let db = crate::db::AppDb::new_for_test(temp.path()).expect("db");
        let provider = FakeProvider {
            state: DesktopLoginAutostartProviderState::Enabled,
            can_modify: true,
            calls: Arc::new(Mutex::new(Vec::new())),
            fail_enable: false,
            fail_read: false,
        };

        let status = set_desktop_login_autostart_with_provider(&db, true, &provider).expect("enable");

        assert!(db.get_frontend_settings().expect("settings").desktop_login_autostart);
        assert_eq!(status.actual_state, DesktopLoginAutostartActualState::Enabled);
    }

    #[test]
    fn enable_failure_does_not_write_settings() {
        let temp = tempfile::tempdir().expect("temp dir");
        let db = crate::db::AppDb::new_for_test(temp.path()).expect("db");
        let provider = FakeProvider {
            state: DesktopLoginAutostartProviderState::Enabled,
            can_modify: true,
            calls: Arc::new(Mutex::new(Vec::new())),
            fail_enable: true,
            fail_read: false,
        };

        assert!(set_desktop_login_autostart_with_provider(&db, true, &provider).is_err());
        assert!(!db.get_frontend_settings().expect("settings").desktop_login_autostart);
    }

    #[test]
    fn readback_mismatch_does_not_write_settings() {
        let temp = tempfile::tempdir().expect("temp dir");
        let db = crate::db::AppDb::new_for_test(temp.path()).expect("db");
        let provider = FakeProvider {
            state: DesktopLoginAutostartProviderState::DisabledByOs,
            can_modify: true,
            calls: Arc::new(Mutex::new(Vec::new())),
            fail_enable: false,
            fail_read: false,
        };

        assert!(set_desktop_login_autostart_with_provider(&db, true, &provider).is_err());
        assert!(!db.get_frontend_settings().expect("settings").desktop_login_autostart);
    }

    #[test]
    fn cannot_modify_does_not_write_settings() {
        let temp = tempfile::tempdir().expect("temp dir");
        let db = crate::db::AppDb::new_for_test(temp.path()).expect("db");
        let provider = FakeProvider {
            state: DesktopLoginAutostartProviderState::Disabled,
            can_modify: false,
            calls: Arc::new(Mutex::new(Vec::new())),
            fail_enable: false,
            fail_read: false,
        };

        assert!(set_desktop_login_autostart_with_provider(&db, true, &provider).is_err());
        assert!(!db.get_frontend_settings().expect("settings").desktop_login_autostart);
    }

    #[test]
    fn status_read_failure_returns_unknown_status() {
        let temp = tempfile::tempdir().expect("temp dir");
        let db = crate::db::AppDb::new_for_test(temp.path()).expect("db");
        let provider = FakeProvider {
            state: DesktopLoginAutostartProviderState::Enabled,
            can_modify: true,
            calls: Arc::new(Mutex::new(Vec::new())),
            fail_enable: false,
            fail_read: true,
        };

        let status = get_desktop_login_autostart_status_with_provider(&db, &provider).expect("status");

        assert_eq!(
            status.actual_state,
            DesktopLoginAutostartActualState::Unknown(DesktopLoginAutostartUnknownReason::ReadFailed)
        );
        assert!(status.can_modify);
    }

    #[test]
    fn status_prefers_broken_entry_over_descriptor_missing_path() {
        let temp = tempfile::tempdir().expect("temp dir");
        let db = crate::db::AppDb::new_for_test(temp.path()).expect("db");
        let provider = FakeProvider {
            state: DesktopLoginAutostartProviderState::Broken {
                found: "/missing/lianyin".to_string(),
            },
            can_modify: true,
            calls: Arc::new(Mutex::new(Vec::new())),
            fail_enable: false,
            fail_read: false,
        };

        let status = get_desktop_login_autostart_status_with_provider_and_descriptor_reason(
            &db,
            &provider,
            Some(DesktopLoginAutostartUnknownReason::MissingExecutablePath),
        )
        .expect("status");

        assert_eq!(
            status.actual_state,
            DesktopLoginAutostartActualState::Broken {
                found: "/missing/lianyin".to_string()
            }
        );
        assert!(!status.can_modify);
    }

    #[test]
    fn status_keeps_disabled_entry_when_descriptor_cannot_modify() {
        let temp = tempfile::tempdir().expect("temp dir");
        let db = crate::db::AppDb::new_for_test(temp.path()).expect("db");
        let provider = FakeProvider {
            state: DesktopLoginAutostartProviderState::Disabled,
            can_modify: true,
            calls: Arc::new(Mutex::new(Vec::new())),
            fail_enable: false,
            fail_read: false,
        };

        let status = get_desktop_login_autostart_status_with_provider_and_descriptor_reason(
            &db,
            &provider,
            Some(DesktopLoginAutostartUnknownReason::MissingExecutablePath),
        )
        .expect("status");

        assert_eq!(status.actual_state, DesktopLoginAutostartActualState::Disabled);
        assert!(!status.can_modify);
    }
}
