//! 应用设置数据结构
//!
//! 分为前端设置（UI 相关）和后端设置（引擎/服务相关）。
//! 两者独立持久化到数据库。

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::endpoint::DEFAULT_PORT;

mod player;
pub use player::{
    GlassOptics, LyricTranslation, PlayerEffectSettings, PlayerGlassSettings, PlayerLightMode, PlayerPreferences,
    PlayerToolbarStyle, ShellGlassSettings,
};

// ─── CloseBehavior ────────────────────────────────────────────

/// 关闭窗口时的行为。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum CloseBehavior {
    /// 退出应用
    Exit,
    /// 最小化到托盘（后台运行）
    #[default]
    Tray,
}

// ─── AudioStreamQuality ───────────────────────────────────────

/// 跨网络播放时的 Opus 编码传输质量。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum AudioStreamQuality {
    /// 自动根据网络条件选择
    #[default]
    Auto,
    /// 低质量（节省带宽）
    Low,
    /// 中等质量
    Medium,
    /// 高质量
    High,
}

// ─── RemotePlayMode ───────────────────────────────────────────

/// 播放远程音乐库中的音乐时使用的方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum RemotePlayMode {
    /// 优先传输文件再本地解码播放
    #[default]
    PreferFile,
    /// 始终使用音频流传输
    AlwaysStream,
}

// ─── FontSelection ────────────────────────────────────────────

/// 用户选择的界面字体。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FontSelection {
    /// 自动选择应用默认字体
    #[default]
    Auto,
    /// 使用系统字体家族
    SystemFamily { family: String },
    /// 使用已导入字体
    Imported { id: Uuid },
}

/// Lyrics can follow the interface without copying its current font family.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LyricFont {
    #[default]
    Auto,
    Interface,
    Family(String),
}

// ─── FrontendSettings ─────────────────────────────────────────

/// 启动及设置修改时应用的显示偏好；系统临时切换不回写。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum DisplayMode {
    #[default]
    Normal,
    Fullscreen,
}

/// 界面出帧上限，不改变显示器刷新率或播放时钟。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum FrameRateLimit {
    #[default]
    Adaptive,
    /// 不限制应用出帧，并请求关闭垂直同步；实际呈现仍受平台能力约束。
    Unlimited,
    Fps90,
    Fps60,
    Fps30,
}

/// Application UI scale relative to the system DPI scale.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum UiScalePreference {
    Percent80,
    Percent90,
    #[default]
    Percent100,
    Percent110,
    Percent125,
    Percent150,
    Percent50,
    Percent200,
}

impl UiScalePreference {
    pub fn factor(self) -> f32 {
        match self {
            Self::Percent80 => 0.8,
            Self::Percent90 => 0.9,
            Self::Percent100 => 1.0,
            Self::Percent110 => 1.1,
            Self::Percent125 => 1.25,
            Self::Percent150 => 1.5,
            Self::Percent50 => 0.5,
            Self::Percent200 => 2.0,
        }
    }
}

/// 本机渲染后端偏好，下次启动生效；实际可选项由前端平台能力限定。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RenderBackend {
    Vulkan,
    Dx12,
    Metal,
    #[default]
    #[serde(other)]
    Auto,
}

/// 前端设置（UI 相关），持久化到本地数据库。
///
/// 对应设置页的「通用」「界面」以及全屏播放控制面板。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FrontendSettings {
    /// Remember the last explicit choice. Keep the home overview concise on a fresh install.
    #[serde(default)]
    pub home_shortcuts_open: bool,
    #[serde(default)]
    pub musiclist_rows: bool,
    #[serde(default)]
    pub player: PlayerPreferences,
    #[serde(default)]
    pub lyric_font: LyricFont,
    #[serde(default)]
    pub shell_glass: ShellGlassSettings,
    #[serde(default)]
    pub render_backend: RenderBackend,
    #[serde(default)]
    pub display_mode: DisplayMode,
    #[serde(default)]
    pub frame_rate_limit: FrameRateLimit,
    #[serde(default)]
    pub ui_scale: UiScalePreference,
    /// 当前主题标识（"System"、"DarkFlat" 或 "LightFlat"）
    pub theme_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme_accent: Option<[u8; 3]>,
    /// 关闭窗口时的行为
    pub close_behavior: CloseBehavior,
    /// 桌面端用户登录后自启动 GUI，并固定隐藏到托盘
    #[serde(default)]
    pub desktop_login_autostart: bool,
    /// 启动后异步检查公开新版本，旧设置默认开启。
    #[serde(default = "default_check_updates")]
    pub check_updates: bool,
    /// 用户选择的界面字体
    #[serde(default)]
    pub font_selection: FontSelection,
    /// 用户选择的界面语言（None 表示跟随系统）。
    ///
    /// 变更在下次启动生效。
    #[serde(default)]
    pub locale: Option<String>,
}

fn default_check_updates() -> bool {
    true
}

impl Default for FrontendSettings {
    fn default() -> Self {
        Self {
            home_shortcuts_open: false,
            musiclist_rows: false,
            player: PlayerPreferences::default(),
            lyric_font: LyricFont::Auto,
            shell_glass: ShellGlassSettings::default(),
            render_backend: RenderBackend::Auto,
            theme_id: String::from("LightFlat"),
            theme_accent: None,
            display_mode: DisplayMode::Normal,
            frame_rate_limit: FrameRateLimit::Adaptive,
            ui_scale: UiScalePreference::default(),
            close_behavior: CloseBehavior::default(),
            desktop_login_autostart: false,
            check_updates: true,
            font_selection: FontSelection::Auto,
            locale: None,
        }
    }
}

// ─── BackendSettings ──────────────────────────────────────────

/// Default for existing differences in independently adopted catalog metadata.
/// Each operation snapshots this value; it does not alter file maintenance.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CatalogUpdatePolicy {
    #[default]
    AcceptSource,
    KeepLocal,
    Ask,
}

/// Local sending policy, independent of the peer's congestion controller.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CongestionControl {
    #[default]
    Cubic,
    Bbr3,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ListenPort {
    Auto,
    #[serde(untagged)]
    Fixed(std::num::NonZeroU16),
}

impl std::str::FromStr for ListenPort {
    type Err = &'static str;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "auto" => Ok(Self::Auto),
            _ => value.parse().map(Self::Fixed).map_err(|_| "expected auto or 1–65535"),
        }
    }
}

impl ListenPort {
    pub fn fixed(self) -> Option<u16> {
        match self {
            Self::Auto => None,
            Self::Fixed(port) => Some(port.get()),
        }
    }
}

/// The settings used when binding the current endpoint. An automatic port
/// remains automatic even after an actual socket number has been assigned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkStartupPreferences {
    pub fixed_listen_port: Option<u16>,
    pub nat: bool,
    pub congestion: CongestionControl,
}

impl From<&BackendSettings> for NetworkStartupPreferences {
    fn from(settings: &BackendSettings) -> Self {
        Self {
            fixed_listen_port: settings.fixed_listen_port(),
            nat: settings.enhanced_connection_enabled,
            congestion: settings.congestion_control,
        }
    }
}

/// What may be retained from an actual source. This never selects the source.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioRetention {
    Direct,
    #[default]
    Cache,
    Save,
}

impl AudioRetention {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::Cache => "cache",
            Self::Save => "save",
        }
    }

    pub const fn from_solidify(enabled: bool) -> Self {
        if enabled { Self::Save } else { Self::Cache }
    }
}

impl std::str::FromStr for AudioRetention {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "direct" => Ok(Self::Direct),
            "cache" => Ok(Self::Cache),
            "save" => Ok(Self::Save),
            _ => Err("expected direct, cache or save"),
        }
    }
}

// Keep the legacy boolean read-only. Old stored profiles without either field
// used automatic saving, while newly created profiles explicitly choose Cache.
mod stored_retention {
    use super::{AudioRetention, Deserialize, Serialize};

    #[derive(Deserialize)]
    struct Stored {
        audio_retention: Option<AudioRetention>,
        solidify_audio_cache: Option<bool>,
    }

    pub fn deserialize<'de, D: serde::Deserializer<'de>>(input: D) -> Result<AudioRetention, D::Error> {
        let stored = Stored::deserialize(input)?;
        Ok(stored
            .audio_retention
            .unwrap_or_else(|| AudioRetention::from_solidify(stored.solidify_audio_cache.unwrap_or(true))))
    }

    pub fn serialize<S: serde::Serializer>(value: &AudioRetention, output: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Current {
            audio_retention: AudioRetention,
        }
        Current {
            audio_retention: *value,
        }
        .serialize(output)
    }
}

/// 后端设置（引擎/服务相关），持久化到本地数据库。
///
/// 对应设置页的 Playback 和 Network 选项卡。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackendSettings {
    #[serde(default)]
    pub file_playback_behavior: super::audio_input::FilePlaybackBehavior,
    #[serde(default)]
    pub catalog_update_policy: CatalogUpdatePolicy,
    #[serde(default = "default_enabled")]
    pub automatic_auxiliary_fetch: bool,
    #[serde(default = "default_enabled")]
    pub retain_referenced_covers: bool,
    // ── 播放设置 ──
    /// 交叉淡入淡出（歌曲切换时的渐入渐出效果）
    pub crossfade: bool,
    /// 无缝播放（Gapless）
    pub gapless: bool,
    /// 平衡音量（标准化音量，ReplayGain）
    pub volume_normalize: bool,
    /// 音频流传输质量
    pub audio_stream_quality: AudioStreamQuality,
    /// 远程播放方式
    pub remote_play_mode: RemotePlayMode,

    /// 是否接收其它设备的代激活请求；与本地账户及激活状态无关。
    #[serde(default = "default_assisted_activation_receiving")]
    pub assisted_activation_receiving_enabled: bool,

    // ── 网络设置 ──
    /// 自动发现（mDNS）
    pub auto_discover: bool,
    /// 远端设备占用请求是否自动审批，默认关闭。
    #[serde(default)]
    pub auto_approve_hw_occupy: bool,
    /// 监听端口
    #[serde(default = "default_listen_port")]
    pub listen_port: u16,
    /// 由系统分配监听端口。旧配置缺此字段时保留固定值。
    #[serde(default)]
    pub listen_port_auto: bool,
    /// 网络服务是否启用（P2P、mDNS、远程访问等）
    #[serde(default)]
    pub network_services_enabled: bool,
    /// 使用官方发现与协调尝试跨网络直连；保存后下次启动生效。
    #[serde(default = "default_enhanced_connection")]
    pub enhanced_connection_enabled: bool,
    #[serde(default)]
    pub congestion_control: CongestionControl,
    /// 使用保存地址探测已知设备；保存后对后续探测生效。
    #[serde(default = "default_enabled")]
    pub ip_history_probe_enabled: bool,
    /// Android 增强扫描（MulticastLock）是否启用
    #[serde(default)]
    pub enhanced_scan_enabled: bool,
    #[serde(flatten, with = "stored_retention")]
    pub audio_retention: AudioRetention,
    #[serde(default = "default_enabled")]
    pub skip_lossy_upscales: bool,
}

fn default_enabled() -> bool {
    true
}

fn default_enhanced_connection() -> bool {
    true
}

fn default_assisted_activation_receiving() -> bool {
    true
}

impl BackendSettings {
    pub fn fixed_listen_port(&self) -> Option<u16> {
        (!self.listen_port_auto).then_some(self.listen_port)
    }

    pub fn set_listen_port(&mut self, fixed: Option<u16>) {
        self.listen_port_auto = fixed.is_none();
        if let Some(port) = fixed {
            self.listen_port = port;
        }
    }
}

fn default_listen_port() -> u16 {
    DEFAULT_PORT
}

impl Default for BackendSettings {
    fn default() -> Self {
        Self {
            file_playback_behavior: super::audio_input::FilePlaybackBehavior::default(),
            catalog_update_policy: CatalogUpdatePolicy::default(),
            automatic_auxiliary_fetch: true,
            retain_referenced_covers: true,
            crossfade: false,
            gapless: true,
            volume_normalize: false,
            audio_stream_quality: AudioStreamQuality::default(),
            remote_play_mode: RemotePlayMode::default(),
            assisted_activation_receiving_enabled: true,
            auto_discover: true,
            auto_approve_hw_occupy: false,
            listen_port: DEFAULT_PORT,
            listen_port_auto: true,
            network_services_enabled: false,
            enhanced_connection_enabled: true,
            congestion_control: CongestionControl::default(),
            ip_history_probe_enabled: true,
            enhanced_scan_enabled: false,
            audio_retention: AudioRetention::default(),
            skip_lossy_upscales: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn shell_blur_restores_legacy_radius_and_persists_custom_radius() {
        let legacy: ShellGlassSettings = serde_json::from_value(json!({})).unwrap();
        assert_eq!(serde_json::to_value(legacy.normalized()).unwrap()["blur"], 12.0);

        let custom: ShellGlassSettings = serde_json::from_value(json!({"blur": 0.0})).unwrap();
        assert_eq!(serde_json::to_value(custom.normalized()).unwrap()["blur"], 0.0);

        let excessive: ShellGlassSettings = serde_json::from_value(json!({"blur": 200.0})).unwrap();
        assert_eq!(serde_json::to_value(excessive.normalized()).unwrap()["blur"], 120.0);
    }

    #[test]
    fn player_preferences_restore_legacy_defaults_and_preserve_saved_choices() {
        let mut value = serde_json::to_value(FrontendSettings::default()).unwrap();
        value.as_object_mut().unwrap().remove("player");
        value.as_object_mut().unwrap().remove("shell_glass");
        value.as_object_mut().unwrap().remove("lyric_font");
        let legacy: FrontendSettings = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(legacy.shell_glass, ShellGlassSettings::default());
        assert_eq!(legacy.lyric_font, LyricFont::Auto);
        let restored = serde_json::to_value(legacy).unwrap();
        assert_eq!(restored["player"]["portrait_scale_percent"], 100);
        assert_eq!(restored["player"]["landscape_scale_percent"], 100);
        let mobile = cfg!(any(target_os = "android", target_os = "ios"));
        assert_eq!(
            restored["player"]["effects"],
            json!({
                "dynamic": !mobile, "adaptive": !mobile,
                "manual_fps": if mobile { 1 } else { 45 },
                "resolution_percent": if mobile { 25 } else { 50 },
            })
        );
        value["player"] = json!({
            "scale_percent": 75,
            "light_mode": "dark", "toolbar": "simple",
            "effects": {"dynamic": false, "adaptive": false, "manual_fps": 30,
                        "resolution_percent": 75},
            "glass": {"blur": 12.0, "opacity": 0.25},
        });
        let mut shell_glass = ShellGlassSettings::default();
        shell_glass.playback.opacity = 0.55;
        value["shell_glass"] = json!(shell_glass);
        value["lyric_font"] = json!({"family": "Noto Serif CJK SC"});
        let saved: FrontendSettings = serde_json::from_value(value).unwrap();
        let restored = serde_json::to_value(saved).unwrap();
        assert_eq!(restored["player"]["portrait_scale_percent"], 75);
        assert_eq!(restored["player"]["landscape_scale_percent"], 75);
        assert_eq!(restored["player"]["light_mode"], "dark");
        assert_eq!(restored["player"]["toolbar"], "simple");
        assert_eq!(
            restored["player"]["effects"],
            json!({
                "dynamic": false, "adaptive": false, "manual_fps": 30,
                "resolution_percent": 75,
            })
        );
        assert_eq!(restored["player"]["glass"]["blur"], 12.0);
        assert_eq!(restored["player"]["glass"]["opacity"], 0.25);
        assert_eq!(restored["shell_glass"], json!(shell_glass));
        assert_eq!(restored["lyric_font"], json!({"family": "Noto Serif CJK SC"}));
        assert!((restored["player"]["glass"]["ior"].as_f64().unwrap() - 1.2).abs() < 0.00001);
    }

    #[test]
    fn player_lyrics_restore_platform_defaults_and_remember_explicit_choices() {
        let mut player: PlayerPreferences = serde_json::from_value(json!({"scale_percent":100})).unwrap();
        assert_eq!(player.word_lyrics, !cfg!(any(target_os = "android", target_os = "ios")));
        assert_eq!(player.lyric_translation, LyricTranslation::Auto);
        player.word_lyrics = !player.word_lyrics;
        for value in [
            LyricTranslation::Off,
            LyricTranslation::Language("zh-Hant".parse().unwrap()),
        ] {
            player.lyric_translation = value;
            let saved = serde_json::to_value(player).unwrap();
            assert_eq!(
                serde_json::from_value::<PlayerPreferences>(saved).unwrap().normalized(),
                player
            );
        }
    }

    #[test]
    fn player_effect_settings_preserve_low_frame_rate_and_resolution() {
        let value: PlayerPreferences = serde_json::from_value(json!({
            "effects": {"dynamic": true, "adaptive": false, "manual_fps": 1,
                        "resolution_percent": 10}
        }))
        .unwrap();
        let saved = serde_json::to_value(value.normalized()).unwrap();
        assert_eq!(saved["effects"]["manual_fps"], 1);
        assert_eq!(saved["effects"]["resolution_percent"], 10);
    }

    #[test]
    fn player_page_scale_normalizes_to_the_control_range() {
        for (input, expected) in [(0, 50), (88, 90), (100, 100), (255, 125)] {
            let value: PlayerPreferences = serde_json::from_value(json!({"scale_percent": input})).unwrap();
            let normalized = value.normalized();
            assert_eq!(normalized.portrait_scale_percent, expected);
            assert_eq!(normalized.landscape_scale_percent, expected);
        }
        let preferences: PlayerPreferences = serde_json::from_value(json!({
            "scale_percent": 255,
            "portrait_scale_percent": 88,
        }))
        .unwrap();
        let normalized = preferences.normalized();
        let persisted = serde_json::to_value(normalized).unwrap();
        assert_eq!(persisted["portrait_scale_percent"], 90);
        assert_eq!(persisted["landscape_scale_percent"], 125);
        assert_eq!(
            serde_json::from_value::<PlayerPreferences>(persisted).unwrap(),
            normalized
        );
    }

    #[test]
    fn cli_release_update_policy_defaults_to_source_and_roundtrips_saved_choices() {
        let mut value = serde_json::to_value(BackendSettings::default()).unwrap();
        value.as_object_mut().unwrap().remove("catalog_update_policy");
        let legacy: BackendSettings = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(
            serde_json::to_value(legacy).unwrap()["catalog_update_policy"],
            "accept_source"
        );
        for policy in ["accept_source", "keep_local", "ask"] {
            value["catalog_update_policy"] = json!(policy);
            let restored: BackendSettings = serde_json::from_value(value.clone()).unwrap();
            assert_eq!(serde_json::to_value(restored).unwrap()["catalog_update_policy"], policy);
        }
    }

    #[test]
    fn ip_history_probe_defaults_on_and_preserves_saved_opt_out() {
        let mut legacy = serde_json::to_value(BackendSettings::default()).unwrap();
        legacy.as_object_mut().unwrap().remove("ip_history_probe_enabled");
        let restored: BackendSettings = serde_json::from_value(legacy.clone()).unwrap();
        assert_eq!(
            serde_json::to_value(restored).unwrap()["ip_history_probe_enabled"],
            true
        );
        legacy["ip_history_probe_enabled"] = json!(false);
        let saved: BackendSettings = serde_json::from_value(legacy).unwrap();
        assert_eq!(serde_json::to_value(saved).unwrap()["ip_history_probe_enabled"], false);
    }

    #[test]
    fn enhanced_connection_defaults_on_and_preserves_saved_opt_out() {
        let mut legacy = serde_json::to_value(BackendSettings::default()).unwrap();
        legacy.as_object_mut().unwrap().remove("enhanced_connection_enabled");
        let restored: BackendSettings = serde_json::from_value(legacy.clone()).unwrap();
        assert_eq!(
            serde_json::to_value(restored).unwrap()["enhanced_connection_enabled"],
            true
        );
        legacy["enhanced_connection_enabled"] = json!(false);
        let saved: BackendSettings = serde_json::from_value(legacy).unwrap();
        assert_eq!(
            serde_json::to_value(saved).unwrap()["enhanced_connection_enabled"],
            false
        );
    }

    #[test]
    fn assisted_activation_receiving_defaults_on_and_roundtrips_saved_choice() {
        assert!(BackendSettings::default().assisted_activation_receiving_enabled);
        let mut value = serde_json::to_value(BackendSettings::default()).unwrap();
        value
            .as_object_mut()
            .unwrap()
            .remove("assisted_activation_receiving_enabled");
        assert!(
            serde_json::from_value::<BackendSettings>(value.clone())
                .unwrap()
                .assisted_activation_receiving_enabled
        );
        value["assisted_activation_receiving_enabled"] = json!(false);
        let settings: BackendSettings = serde_json::from_value(value).unwrap();
        assert!(!settings.assisted_activation_receiving_enabled);
        assert_eq!(
            serde_json::to_value(settings).unwrap()["assisted_activation_receiving_enabled"],
            false
        );
    }

    #[test]
    fn render_backend_preserves_choice_and_defaults_legacy_settings() {
        let mut value = json!({"theme_id":"DarkFlat", "close_behavior":"Tray"});
        let legacy: FrontendSettings = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(legacy).unwrap()["render_backend"], "Auto");
        for backend in ["Auto", "Vulkan", "Dx12", "Metal"] {
            value["render_backend"] = json!(backend);
            let loaded: FrontendSettings = serde_json::from_value(value.clone()).unwrap();
            let saved = serde_json::to_value(loaded).unwrap();
            assert_eq!(saved["render_backend"], backend);
            assert_eq!(saved["theme_id"], "DarkFlat");
        }
        value["render_backend"] = json!("FutureBackend");
        let loaded: FrontendSettings = serde_json::from_value(value).unwrap();
        let saved = serde_json::to_value(loaded).unwrap();
        assert_eq!(saved["render_backend"], "Auto");
        assert_eq!(saved["theme_id"], "DarkFlat");
    }

    #[test]
    fn update_check_legacy_default_and_saved_choice_roundtrip() {
        let legacy: FrontendSettings =
            serde_json::from_value(json!({"theme_id":"LightFlat", "close_behavior":"Tray"})).unwrap();
        assert!(legacy.check_updates);
        assert!(FrontendSettings::default().check_updates);
        for enabled in [false, true] {
            let settings = FrontendSettings {
                check_updates: enabled,
                ..FrontendSettings::default()
            };
            let loaded: FrontendSettings = serde_json::from_slice(&serde_json::to_vec(&settings).unwrap()).unwrap();
            assert_eq!(loaded.check_updates, enabled);
        }
    }

    #[test]
    fn backend_settings_auto_approve_defaults_off_and_preserves_saved_choice() {
        assert!(!BackendSettings::default().auto_approve_hw_occupy);
        let mut value = json!({
            "crossfade": false,
            "gapless": true,
            "volume_normalize": false,
            "audio_stream_quality": "Auto",
            "remote_play_mode": "PreferFile",
            "auto_discover": true
        });
        let legacy: BackendSettings = serde_json::from_value(value.clone()).unwrap();
        assert!(!legacy.auto_approve_hw_occupy);
        for enabled in [true, false] {
            value["auto_approve_hw_occupy"] = json!(enabled);
            let saved: BackendSettings = serde_json::from_value(value.clone()).unwrap();
            assert_eq!(saved.auto_approve_hw_occupy, enabled);
        }
    }

    #[test]
    fn display_mode_and_frame_rate_limit_legacy_defaults_and_roundtrip() {
        let mut value = json!({"theme_id": "DarkFlat", "close_behavior": "Tray"});
        let legacy: FrontendSettings = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(legacy.display_mode, DisplayMode::Normal);
        assert_eq!(legacy.frame_rate_limit, FrameRateLimit::Adaptive);
        value["display_mode"] = json!("Fullscreen");
        value["frame_rate_limit"] = json!("Fps60");
        let selected: FrontendSettings = serde_json::from_value(value).unwrap();
        let saved = serde_json::to_value(&selected).unwrap();
        assert_eq!(saved["display_mode"], "Fullscreen");
        assert_eq!(saved["frame_rate_limit"], "Fps60");
        assert_eq!(saved["theme_id"], "DarkFlat");
    }

    #[test]
    fn frame_rate_limit_unlimited_survives_settings_roundtrip() {
        let settings: FrontendSettings = serde_json::from_value(json!({
            "theme_id": "DarkFlat",
            "close_behavior": "Tray",
            "frame_rate_limit": "Unlimited"
        }))
        .expect("unlimited is a saved frame rate preference");
        assert_eq!(serde_json::to_value(settings).unwrap()["frame_rate_limit"], "Unlimited");
    }

    #[test]
    fn backend_settings_default_uses_automatic_listen_port() {
        let settings = BackendSettings::default();

        assert_eq!(settings.listen_port, DEFAULT_PORT);
        assert!(settings.listen_port_auto);
    }

    #[test]
    fn backend_settings_missing_listen_port_auto_defaults_to_fixed_mode() {
        let settings: BackendSettings = serde_json::from_value(json!({
            "crossfade": false,
            "gapless": true,
            "volume_normalize": false,
            "audio_stream_quality": "Auto",
            "remote_play_mode": "PreferFile",
            "auto_discover": true,
            "auto_approve_hw_occupy": true,
            "listen_port": DEFAULT_PORT,
            "network_services_enabled": false
        }))
        .expect("deserialize backend settings without listen_port_auto");

        assert!(!settings.listen_port_auto);
    }

    #[test]
    fn backend_settings_missing_enhanced_scan_defaults_false() {
        let settings: BackendSettings = serde_json::from_value(json!({
            "crossfade": false,
            "gapless": true,
            "volume_normalize": false,
            "audio_stream_quality": "Auto",
            "remote_play_mode": "PreferFile",
            "auto_discover": true,
            "auto_approve_hw_occupy": true,
            "listen_port": DEFAULT_PORT,
            "network_services_enabled": false
        }))
        .expect("deserialize backend settings without enhanced_scan_enabled");

        assert!(!settings.enhanced_scan_enabled);
    }

    #[test]
    fn frontend_settings_missing_desktop_login_autostart_defaults_false() {
        let settings: FrontendSettings = serde_json::from_value(json!({
            "theme_id": "LightFlat",
            "close_behavior": "Tray",
            "font_selection": { "type": "auto" },
            "locale": null
        }))
        .expect("deserialize frontend settings without desktop_login_autostart");

        assert!(!settings.desktop_login_autostart);
    }

    #[test]
    fn legacy_auto_start_is_ignored_for_unreleased_config() {
        let settings: FrontendSettings = serde_json::from_value(json!({
            "theme_id": "LightFlat",
            "close_behavior": "Tray",
            "auto_start": true,
            "font_selection": { "type": "auto" },
            "locale": null
        }))
        .expect("deserialize frontend settings with legacy auto_start");

        assert!(!settings.desktop_login_autostart);
    }

    #[test]
    fn frontend_settings_missing_font_selection_defaults_auto() {
        let settings: FrontendSettings = serde_json::from_value(json!({
            "theme_id": "LightFlat",
            "close_behavior": "Tray",
            "desktop_login_autostart": false,
            "locale": null
        }))
        .expect("deserialize frontend settings without font_selection");

        assert_eq!(settings.font_selection, FontSelection::Auto);
    }
}

#[cfg(test)]
mod resource_retention_tests {
    #[test]
    fn resource_retention_new_profiles_keep_audio_private() {
        let fresh = super::BackendSettings::default();
        let serialized = serde_json::to_value(&fresh).unwrap();
        assert_eq!(serialized["audio_retention"], "cache");
        assert!(serialized.get("solidify_audio_cache").is_none());
        assert!(fresh.skip_lossy_upscales);
        for enabled in [false, true] {
            let mut stored = serde_json::to_value(&fresh).unwrap();
            stored.as_object_mut().unwrap().remove("audio_retention");
            stored["solidify_audio_cache"] = enabled.into();
            let upgraded: super::BackendSettings = serde_json::from_value(stored).unwrap();
            assert_eq!(
                serde_json::to_value(upgraded).unwrap()["audio_retention"],
                if enabled { "save" } else { "cache" }
            );
        }
    }

    #[test]
    fn resource_retention_old_settings_default_to_solidification() {
        let mut stored = serde_json::to_value(super::BackendSettings::default()).unwrap();
        stored.as_object_mut().unwrap().remove("audio_retention");
        stored.as_object_mut().unwrap().remove("skip_lossy_upscales");
        let settings: super::BackendSettings = serde_json::from_value(stored).unwrap();
        assert_eq!(serde_json::to_value(&settings).unwrap()["audio_retention"], "save");
        assert!(settings.skip_lossy_upscales);
        let mut both = serde_json::to_value(settings).unwrap();
        both["audio_retention"] = "direct".into();
        both["solidify_audio_cache"] = true.into();
        let settings: super::BackendSettings = serde_json::from_value(both).unwrap();
        assert_eq!(serde_json::to_value(settings).unwrap()["audio_retention"], "direct");
    }
}
