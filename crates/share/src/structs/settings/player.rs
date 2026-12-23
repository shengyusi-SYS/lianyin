//! Fullscreen-player preferences. Transient UI and measured frame rates stay
//! outside the saved settings; the independent scene renderer consumes values.
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlayerLightMode {
    #[default]
    Auto,
    Light,
    Dark,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlayerToolbarStyle {
    #[default]
    Glass,
    Simple,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GlassOptics {
    pub thickness: f32,
    pub distance: f32,
    pub dispersion: f32,
    pub ior: f32,
    pub fresnel: f32,
    pub glare: f32,
    pub opacity: f32,
}
impl Default for GlassOptics {
    fn default() -> Self {
        Self {
            thickness: 10.0,
            distance: 0.15,
            dispersion: 4.0,
            ior: 1.2,
            fresnel: 0.02,
            glare: 0.10,
            opacity: 0.0,
        }
    }
}

fn within(value: f32, min: f32, max: f32, fallback: f32) -> f32 {
    if value.is_finite() {
        value.clamp(min, max)
    } else {
        fallback
    }
}

impl GlassOptics {
    pub fn normalized(self, defaults: Self) -> Self {
        Self {
            thickness: within(self.thickness, 0.0, 120.0, defaults.thickness),
            distance: within(self.distance, 0.0, 1.5, defaults.distance),
            dispersion: within(self.dispersion, 0.0, 50.0, defaults.dispersion),
            ior: within(self.ior, 1.0, 2.5, defaults.ior),
            fresnel: within(self.fresnel, 0.0, 1.0, defaults.fresnel),
            glare: within(self.glare, 0.0, 1.0, defaults.glare),
            opacity: within(self.opacity, 0.0, 1.0, defaults.opacity),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlayerGlassSettings {
    #[serde(flatten)]
    pub optics: GlassOptics,
    /// Radius of the fullscreen scene backdrop, in logical pixels.
    pub blur: f32,
}

impl Default for PlayerGlassSettings {
    fn default() -> Self {
        Self {
            optics: GlassOptics::default(),
            blur: 1.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShellGlassSettings {
    pub playback: GlassOptics,
    pub navigation: GlassOptics,
    /// Radius of the shared shell backdrop, in UI logical pixels.
    pub blur: f32,
}

impl Default for ShellGlassSettings {
    fn default() -> Self {
        let playback = GlassOptics {
            thickness: 11.0,
            distance: 0.29,
            dispersion: 27.0,
            ior: 1.03,
            fresnel: 0.0,
            glare: 0.01,
            opacity: 0.38,
        };
        let navigation = GlassOptics {
            thickness: 6.0,
            distance: 0.15,
            dispersion: 0.0,
            ior: 1.10,
            fresnel: 0.0,
            glare: 0.01,
            opacity: 0.68,
        };
        Self {
            playback,
            navigation,
            blur: 12.0,
        }
    }
}

impl ShellGlassSettings {
    pub fn normalized(self) -> Self {
        let defaults = Self::default();
        Self {
            playback: self.playback.normalized(defaults.playback),
            navigation: self.navigation.normalized(defaults.navigation),
            blur: within(self.blur, 0.0, 120.0, defaults.blur),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlayerEffectSettings {
    pub dynamic: bool,
    pub adaptive: bool,
    pub manual_fps: u16,
    pub resolution_percent: u8,
}
impl Default for PlayerEffectSettings {
    fn default() -> Self {
        let mobile = cfg!(any(target_os = "android", target_os = "ios"));
        Self {
            dynamic: !mobile,
            adaptive: !mobile,
            manual_fps: if mobile { 1 } else { 45 },
            resolution_percent: if mobile { 25 } else { 50 },
        }
    }
}

/// Explicit selection survives tracks that do not carry the chosen translation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LyricTranslation {
    #[default]
    Auto,
    Off,
    Language(tinystr::TinyAsciiStr<64>),
}

const WORD_LYRICS_DEFAULT: bool = !cfg!(any(target_os = "android", target_os = "ios"));

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(from = "StoredPlayerPreferences")]
pub struct PlayerPreferences {
    pub portrait_scale_percent: u8,
    pub landscape_scale_percent: u8,
    pub light_mode: PlayerLightMode,
    pub toolbar: PlayerToolbarStyle,
    pub word_lyrics: bool,
    pub lyric_translation: LyricTranslation,
    pub glass: PlayerGlassSettings,
    pub effects: PlayerEffectSettings,
}

impl Default for PlayerPreferences {
    fn default() -> Self {
        Self {
            portrait_scale_percent: 100,
            landscape_scale_percent: 100,
            light_mode: Default::default(),
            toolbar: Default::default(),
            word_lyrics: WORD_LYRICS_DEFAULT,
            lyric_translation: LyricTranslation::Auto,
            glass: Default::default(),
            effects: Default::default(),
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct StoredPlayerPreferences {
    portrait_scale_percent: Option<u8>,
    landscape_scale_percent: Option<u8>,
    scale_percent: Option<u8>,
    light_mode: PlayerLightMode,
    toolbar: PlayerToolbarStyle,
    word_lyrics: Option<bool>,
    lyric_translation: LyricTranslation,
    glass: PlayerGlassSettings,
    effects: PlayerEffectSettings,
}

impl From<StoredPlayerPreferences> for PlayerPreferences {
    fn from(saved: StoredPlayerPreferences) -> Self {
        let fallback = saved.scale_percent.unwrap_or(100);
        Self {
            portrait_scale_percent: saved.portrait_scale_percent.unwrap_or(fallback),
            landscape_scale_percent: saved.landscape_scale_percent.unwrap_or(fallback),
            light_mode: saved.light_mode,
            toolbar: saved.toolbar,
            word_lyrics: saved.word_lyrics.unwrap_or(WORD_LYRICS_DEFAULT),
            lyric_translation: saved.lyric_translation,
            glass: saved.glass,
            effects: saved.effects,
        }
    }
}

impl PlayerPreferences {
    /// Saved settings may be edited by hand. Use the same ranges as the Native
    /// controls before constructing render parameters or writing a new value.
    pub fn normalized(mut self) -> Self {
        // Native pointer Snap reports integer values; enforce the same 5%
        // grid for live preview, keyboard input and saved settings.
        let normalize_scale = |percent: u8| (percent.clamp(50, 125) + 2) / 5 * 5;
        self.portrait_scale_percent = normalize_scale(self.portrait_scale_percent);
        self.landscape_scale_percent = normalize_scale(self.landscape_scale_percent);
        let defaults = PlayerGlassSettings::default();
        self.glass.optics = self.glass.optics.normalized(defaults.optics);
        self.glass.blur = within(self.glass.blur, 1.0, 120.0, defaults.blur);
        self.effects.manual_fps = self.effects.manual_fps.clamp(1, 120);
        self.effects.resolution_percent = self.effects.resolution_percent.clamp(10, 100);
        self
    }
}
