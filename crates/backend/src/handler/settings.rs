//! # Settings 模块
//!
//! 提供应用设置的读写操作。
//!
//! ## 方法列表
//!
//! - [`Handler::get_frontend_settings`] - 获取前端设置
//! - [`Handler::set_frontend_settings`] - 保存前端设置
//! - [`Handler::get_backend_settings`] - 获取后端设置
//! - [`Handler::set_network_preferences`] - 按项保存网络偏好

use anyhow::Result;
use lianyin_share::structs::invoke::{
    GetBackendSettingsReturn, GetDesktopLoginAutostartStatusReturn, GetFrontendSettingsReturn,
    NetworkServicesSettingsStatus, SetAppearancePreferencesInvoke, SetAppearancePreferencesReturn,
    SetAudioRetentionInvoke, SetAudioRetentionReturn, SetCatalogUpdatePolicyInvoke, SetCatalogUpdatePolicyReturn,
    SetClaimAutoApproveInvoke, SetClaimAutoApproveReturn, SetDesktopLoginAutostartInvoke,
    SetDesktopLoginAutostartReturn, SetDisplayModeInvoke, SetDisplayModeReturn, SetEnhancedScanInvoke,
    SetEnhancedScanReturn, SetFontSelectionInvoke, SetFontSelectionReturn, SetFrameRateLimitInvoke,
    SetFrameRateLimitReturn, SetFrontendSettingsInvoke, SetFrontendSettingsReturn, SetNetworkPreferencesInvoke,
    SetUiScaleInvoke, SetUiScaleReturn, SetUpdateCheckEnabledInvoke, SetUpdateCheckEnabledReturn,
};
use lianyin_share::structs::settings::BackendSettings;
use tokio::task;
use tracing::debug;

use super::Handler;

impl Handler {
    #[tracing::instrument(skip_all)]
    pub async fn set_catalog_update_policy(
        &self,
        request: SetCatalogUpdatePolicyInvoke,
    ) -> Result<SetCatalogUpdatePolicyReturn> {
        Ok(self
            .db
            .update_backend_settings(|settings| {
                settings.catalog_update_policy = request.policy;
                Ok(())
            })?
            .catalog_update_policy)
    }

    pub async fn get_network_services_status(&self) -> Result<NetworkServicesSettingsStatus> {
        Ok(NetworkServicesSettingsStatus::new(
            &project_effective_settings(self.db.get_backend_settings()?, None),
            self.network.status(),
            self.network.startup,
        ))
    }

    pub async fn set_network_preferences(
        &self,
        request: SetNetworkPreferencesInvoke,
    ) -> Result<NetworkServicesSettingsStatus> {
        save_network_preferences(&self.db, &self.network, request)
    }

    #[tracing::instrument(skip_all)]
    pub async fn set_skip_lossy_upscales(
        &self,
        request: lianyin_share::structs::invoke::SetSkipLossyUpscalesInvoke,
    ) -> Result<bool> {
        Ok(self.db.set_skip_lossy_upscales(request.enabled)?.skip_lossy_upscales)
    }

    #[tracing::instrument(skip_all)]
    pub async fn get_network_audio_retention(
        &self,
    ) -> Result<lianyin_share::structs::invoke::GetNetworkAudioRetentionReturn> {
        Ok(self.db.complete_copy_sender().library_retention(None))
    }

    #[tracing::instrument(skip_all)]
    pub async fn set_audio_retention(&self, request: SetAudioRetentionInvoke) -> Result<SetAudioRetentionReturn> {
        self.db.set_audio_retention(request.retention)
    }

    #[tracing::instrument(skip_all)]
    pub async fn set_update_check_enabled(
        &self,
        params: SetUpdateCheckEnabledInvoke,
    ) -> Result<SetUpdateCheckEnabledReturn> {
        self.db.update_frontend_settings(move |settings| {
            settings.check_updates = params.enabled;
            Ok(())
        })?;
        Ok(())
    }

    #[tracing::instrument(skip(self))]
    pub async fn set_display_mode(&self, params: SetDisplayModeInvoke) -> Result<SetDisplayModeReturn> {
        self.db.update_frontend_settings(move |settings| {
            settings.display_mode = params.display_mode;
            Ok(())
        })?;
        Ok(())
    }

    #[tracing::instrument(skip(self))]
    pub async fn set_frame_rate_limit(&self, params: SetFrameRateLimitInvoke) -> Result<SetFrameRateLimitReturn> {
        self.db.update_frontend_settings(move |settings| {
            settings.frame_rate_limit = params.frame_rate_limit;
            Ok(())
        })?;
        Ok(())
    }

    #[tracing::instrument(skip_all)]
    pub async fn set_ui_scale(&self, params: SetUiScaleInvoke) -> Result<SetUiScaleReturn> {
        self.db.update_frontend_settings(move |settings| {
            settings.ui_scale = params.ui_scale;
            Ok(())
        })?;
        Ok(())
    }

    /// 保存播放页、歌词和应用栏的外观设置。
    pub async fn set_appearance_preferences(
        &self,
        params: SetAppearancePreferencesInvoke,
    ) -> Result<SetAppearancePreferencesReturn> {
        let preferences = params.normalized();
        self.db.update_frontend_settings(|settings| {
            settings.player = preferences.player;
            settings.lyric_font.clone_from(&preferences.lyric_font);
            settings.shell_glass = preferences.shell_glass;
            Ok(())
        })?;
        Ok(preferences)
    }

    /// 获取前端设置
    pub async fn get_frontend_settings(&self) -> Result<GetFrontendSettingsReturn> {
        let settings = self.db.get_frontend_settings()?;
        debug!(?settings, "Loaded frontend settings");
        Ok(settings)
    }

    /// 保存前端设置
    pub async fn set_frontend_settings(&self, params: SetFrontendSettingsInvoke) -> Result<SetFrontendSettingsReturn> {
        self.db.update_frontend_settings(move |settings| {
            params.apply_to(settings);
            Ok(())
        })?;
        Ok(())
    }

    /// 保存字体选择
    pub async fn set_font_selection(&self, params: SetFontSelectionInvoke) -> Result<SetFontSelectionReturn> {
        let font_selection = params.font_selection;
        let settings = self.db.update_frontend_settings(move |settings| {
            settings.font_selection = font_selection;
            Ok(())
        })?;
        debug!(font_selection = ?settings.font_selection, "Saved font selection");
        Ok(())
    }

    #[tracing::instrument(skip_all, fields(enabled = params.enabled))]
    pub async fn set_desktop_login_autostart(
        &self,
        params: SetDesktopLoginAutostartInvoke,
    ) -> Result<SetDesktopLoginAutostartReturn> {
        let db = self.db.clone();
        task::spawn_blocking(move || {
            crate::platform::desktop_login_autostart::provider::set_desktop_login_autostart(&db, params.enabled)
        })
        .await?
    }

    #[tracing::instrument(skip_all)]
    pub async fn get_desktop_login_autostart_status(&self) -> Result<GetDesktopLoginAutostartStatusReturn> {
        let db = self.db.clone();
        task::spawn_blocking(move || {
            crate::platform::desktop_login_autostart::provider::get_desktop_login_autostart_status(&db)
        })
        .await?
    }

    /// 获取后端设置
    pub async fn get_backend_settings(&self) -> Result<GetBackendSettingsReturn> {
        let settings =
            project_effective_settings(self.db.get_backend_settings()?, self.network.enhanced_scan_effective());
        debug!(?settings, "Loaded backend settings");
        Ok(settings)
    }

    pub async fn set_enhanced_scan(&self, params: SetEnhancedScanInvoke) -> Result<SetEnhancedScanReturn> {
        let enabled = params.enabled;
        #[cfg(not(target_os = "android"))]
        {
            return non_android_enhanced_scan_gate(
                enabled,
                || {
                    let _ = &self.network;
                },
                || {
                    let _ = &self.db;
                },
            );
        }
        #[cfg(target_os = "android")]
        {
            let enabled = if let Some(controller) = self.network.enhanced_scan_controller() {
                controller.set_enabled(enabled, |enabled| {
                    self.db.set_enhanced_scan_enabled(enabled).map(|_| ())
                })?
            } else {
                crate::lifecycle::network::enhanced_scan::persist_without_runtime(enabled, |enabled| {
                    self.db.set_enhanced_scan_enabled(enabled).map(|_| ())
                })?
            };
            Ok(SetEnhancedScanReturn { enabled })
        }
    }

    pub async fn set_claim_auto_approve(&self, params: SetClaimAutoApproveInvoke) -> Result<SetClaimAutoApproveReturn> {
        self.db.update_backend_settings(|settings| {
            settings.auto_approve_hw_occupy = params.enabled;
            Ok(())
        })?;
        Ok(())
    }
}

fn save_network_preferences(
    db: &crate::db::AppDb,
    network: &crate::lifecycle::network::NetworkRuntimeCell,
    update: SetNetworkPreferencesInvoke,
) -> Result<NetworkServicesSettingsStatus> {
    // Match setup: turning sharing off is a no-op. A previous full build's
    // preferences must survive both reads and attempted edits here.
    let settings = if cfg!(feature = "local-preview") {
        let disable = SetNetworkPreferencesInvoke {
            enabled: Some(false),
            ..Default::default()
        };
        anyhow::ensure!(update == disable, "Peer sharing is unavailable in the local preview");
        project_effective_settings(db.get_backend_settings()?, None)
    } else {
        db.update_backend_settings(|settings| {
            update.apply(settings);
            Ok(())
        })?
    };
    Ok(NetworkServicesSettingsStatus::new(
        &settings,
        network.status(),
        network.startup,
    ))
}

fn project_effective_settings(mut settings: BackendSettings, effective: Option<bool>) -> BackendSettings {
    if cfg!(feature = "local-preview") {
        // Only project the running edition. Local preference writes still merge
        // into the original settings, including the full build's network values.
        settings.network_services_enabled = false;
        settings.auto_discover = false;
        settings.auto_approve_hw_occupy = false;
        settings.assisted_activation_receiving_enabled = false;
        settings.ip_history_probe_enabled = false;
        settings.enhanced_scan_enabled = false;
        settings.enhanced_connection_enabled = false;
        settings.set_listen_port(None);
        settings.congestion_control = Default::default();
        settings.audio_stream_quality = Default::default();
        settings.remote_play_mode = Default::default();
    } else if let Some(effective) = effective {
        settings.enhanced_scan_enabled = effective;
    }
    settings
}

#[cfg(test)]
mod tests {
    #[cfg(feature = "local-preview")]
    #[test]
    fn local_preview_keeps_full_build_network_preferences_after_setup() {
        let harness = crate::test_harness::TestHarness::new().expect("harness");
        let storage = harness.new_storage_owner().unwrap();
        let db = storage.app_db();
        let network = crate::lifecycle::network::NetworkRuntimeCell::disabled();
        let initial = db
            .update_backend_settings(|settings| {
                settings.network_services_enabled = true;
                settings.auto_approve_hw_occupy = true;
                settings.assisted_activation_receiving_enabled = true;
                settings.auto_discover = true;
                settings.enhanced_scan_enabled = true;
                settings.enhanced_connection_enabled = true;
                settings.ip_history_probe_enabled = true;
                settings.set_listen_port(Some(42001));
                Ok(())
            })
            .unwrap();
        let enable = SetNetworkPreferencesInvoke {
            enabled: Some(true),
            ..Default::default()
        };
        assert!(save_network_preferences(db, &network, enable).is_err());
        let disable = SetNetworkPreferencesInvoke {
            enabled: Some(false),
            ..Default::default()
        };
        // Neither a direct edit nor a combined "disable and edit" can change
        // the full build's address lookup policy.
        for enabled in [None, Some(false)] {
            let update = SetNetworkPreferencesInvoke {
                enabled,
                ip_history_probe: Some(!initial.ip_history_probe_enabled),
                ..Default::default()
            };
            assert!(save_network_preferences(db, &network, update).is_err());
        }
        let status = save_network_preferences(db, &network, disable).unwrap();
        assert!(!status.enabled && !status.restart_required);
        assert!(!status.ip_history_probe && !status.saved.nat);
        assert_eq!(status.saved.fixed_listen_port, None);
        db.set_skip_lossy_upscales(!initial.skip_lossy_upscales).unwrap();
        let stored = db.get_backend_settings().unwrap();
        assert!(stored.network_services_enabled);
        assert!(stored.auto_approve_hw_occupy && stored.assisted_activation_receiving_enabled);
        assert!(stored.auto_discover && stored.enhanced_scan_enabled && stored.enhanced_connection_enabled);
        assert_eq!(stored.ip_history_probe_enabled, initial.ip_history_probe_enabled);
        assert_eq!(stored.fixed_listen_port(), initial.fixed_listen_port());
        let effective = project_effective_settings(stored, Some(true));
        assert!(!effective.network_services_enabled && !effective.auto_discover && !effective.enhanced_scan_enabled);
        assert!(!effective.auto_approve_hw_occupy && !effective.assisted_activation_receiving_enabled);
        assert_eq!(effective.skip_lossy_upscales, !initial.skip_lossy_upscales);
    }

    #[cfg(not(feature = "local-preview"))]
    #[test]
    fn network_updates_preserve_unrelated_settings_and_report_the_bound_listener() {
        use lianyin_share::structs::{
            lifecycle::NetworkStatus,
            settings::{CongestionControl, ListenPort},
        };
        let harness = crate::test_harness::TestHarness::new().expect("harness");
        let storage = harness.new_storage_owner().unwrap();
        let db = storage.app_db();
        let network = crate::lifecycle::network::NetworkRuntimeCell::disabled();
        let initial = db
            .update_backend_settings(|settings| {
                settings.ip_history_probe_enabled = false;
                settings.automatic_auxiliary_fetch = false;
                settings.network_services_enabled = false;
                Ok(())
            })
            .unwrap();
        let saved = save_network_preferences(
            db,
            &network,
            SetNetworkPreferencesInvoke {
                enabled: Some(true),
                port: Some(ListenPort::Fixed(42001_u16.try_into().unwrap())),
                congestion: Some(CongestionControl::Bbr3),
                nat: Some(false),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(saved.enabled && saved.restart_required && saved.active.is_none());
        assert_eq!(saved.runtime, NetworkStatus::Disabled);
        let current = db.get_backend_settings().unwrap();
        assert_eq!(current.fixed_listen_port(), Some(42001));
        assert!(!current.automatic_auxiliary_fetch && !current.ip_history_probe_enabled);
        let active = NetworkStatus::Running { port: 42001 };
        let pending = NetworkServicesSettingsStatus::new(&current, active.clone(), Some((&initial).into()));
        assert!(pending.restart_required);
        assert_eq!(pending.saved.congestion, CongestionControl::Bbr3);
        assert_eq!(pending.active.unwrap().congestion, CongestionControl::Cubic);
        let mut changed = current.clone();
        changed.ip_history_probe_enabled = true;
        let live = NetworkServicesSettingsStatus::new(&changed, active, Some((&current).into()));
        assert!(!live.restart_required && live.ip_history_probe);
    }

    use lianyin_share::structs::settings::{FontSelection, FrontendSettings};
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[test]
    fn independent_preferences_preserve_other_choices() {
        let mut settings = FrontendSettings {
            font_selection: FontSelection::SystemFamily {
                family: "Source Han Sans SC".into(),
            },
            ..Default::default()
        };
        let font = settings.font_selection.clone();
        SetFrontendSettingsInvoke::HomeShortcutsOpen(true).apply_to(&mut settings);
        SetFrontendSettingsInvoke::MusiclistRows(true).apply_to(&mut settings);
        SetFrontendSettingsInvoke::Theme {
            id: "DarkFlat".into(),
            accent: Some([32, 64, 128]),
        }
        .apply_to(&mut settings);
        assert!(settings.musiclist_rows && settings.home_shortcuts_open);
        assert_eq!(settings.theme_id, "DarkFlat");
        assert_eq!(settings.theme_accent, Some([32, 64, 128]));
        assert_eq!(settings.font_selection, font);
    }

    #[test]
    fn set_enhanced_scan_contract_roundtrips_committed_value() {
        let return_value = SetEnhancedScanReturn { enabled: true };
        let encoded = serde_json::to_vec(&return_value).expect("serialize enhanced scan return");
        let decoded: SetEnhancedScanReturn =
            serde_json::from_slice(&encoded).expect("deserialize enhanced scan return");

        assert!(decoded.enabled);
    }

    #[test]
    #[cfg(not(target_os = "android"))]
    fn enhanced_scan_non_android_invoke_is_unsupported_without_write() {
        let runtime_reads = AtomicUsize::new(0);
        let writes = AtomicUsize::new(0);
        let result = super::non_android_enhanced_scan_gate(
            true,
            || {
                runtime_reads.fetch_add(1, Ordering::SeqCst);
            },
            || {
                writes.fetch_add(1, Ordering::SeqCst);
            },
        );
        assert!(result.is_err());
        assert_eq!(
            runtime_reads.load(Ordering::SeqCst),
            0,
            "unsupported gate must precede runtime reads"
        );
        assert_eq!(
            writes.load(Ordering::SeqCst),
            0,
            "unsupported gate must precede persistence"
        );
    }

    #[test]
    fn enhanced_scan_get_settings_uses_effective_runtime_state() {
        let settings = BackendSettings {
            enhanced_scan_enabled: true,
            ..Default::default()
        };
        assert!(!project_effective_settings(settings, Some(false)).enhanced_scan_enabled);
    }
}

#[cfg(not(target_os = "android"))]
fn non_android_enhanced_scan_gate(
    _enabled: bool,
    runtime_read: impl FnOnce(),
    persist: impl FnOnce(),
) -> Result<SetEnhancedScanReturn> {
    let _ = (runtime_read, persist);
    Err(anyhow::anyhow!("enhanced scan is unsupported on this platform"))
}
