//! Content-driven player rendering. The host owns assets, layout, playback,
//! window redraw policy and the clear foreground UI. One scene may be mounted.
use bevy::prelude::*;
use std::time::Duration;

mod appearance;
mod capture;
mod materials;
mod scene;
pub use appearance::{Appearance, Palette};
pub use capture::set_update_waker;
pub use scene::{inspect, invalidate_environment, mount, unmount};

/// Run host input projection before this set; layout projection runs before
/// `Geometry` in PostUpdate (after Bevy UI layout). Redraw consumers run after it.
#[derive(SystemSet, Debug, Clone, PartialEq, Eq, Hash)]
pub enum SceneSystems {
    Animate,
    Geometry,
}

pub struct PlayerScenePlugin;
impl Plugin for PlayerScenePlugin {
    fn build(&self, app: &mut App) {
        scene::install(app);
    }
}

/// Centered reflection width in physical pixels. The backdrop and water use
/// the full viewport even when the reflected artwork reaches this cap.
pub fn reflection_width(viewport: Vec2) -> f32 {
    viewport.x.min(viewport.y * 2.1)
}

#[derive(Resource, Clone, Copy, Debug, PartialEq)]
pub struct Effects {
    pub dynamic: bool,
    pub adaptive: bool,
    pub manual_fps: f32,
    pub render_scale: f32,
}
impl Default for Effects {
    fn default() -> Self {
        let mobile = cfg!(any(target_os = "android", target_os = "ios"));
        Self {
            dynamic: !mobile,
            adaptive: !mobile,
            manual_fps: if mobile { 1.0 } else { 45.0 },
            render_scale: if mobile { 0.25 } else { 0.5 },
        }
    }
}

/// Physical pixels. Cover coordinates are local to `viewport`; target_size is
/// the full output image extent. `detail_scale` scales contact-shadow offsets.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Geometry {
    pub target_size: UVec2,
    pub viewport: URect,
    pub cover: Rect,
    pub detail_scale: f32,
}
impl Default for Geometry {
    fn default() -> Self {
        Self {
            target_size: UVec2::ONE,
            viewport: URect::from_corners(UVec2::ZERO, UVec2::ONE),
            cover: Rect::from_corners(Vec2::ZERO, Vec2::ONE),
            detail_scale: 1.0,
        }
    }
}

/// Text in top-left physical pixels of the foreground viewport or reflection
/// canvas. Both consumers receive the same actual content from the host.
/// Reflection glyphs mirror horizontally about `position.x + max_width`;
/// foreground glyphs remain left-aligned at `position.x`.
#[derive(Clone, Debug, PartialEq)]
pub struct TextRun {
    pub text: String,
    pub position: Vec2,
    pub font: TextFont,
    pub color: Color,
    pub line_height: f32,
    pub letter_spacing: f32,
    pub max_width: f32,
    /// Optional visible line limit after native wrapping, without changing `text`.
    pub max_lines: Option<u32>,
}

#[derive(Resource, Clone, PartialEq)]
pub struct SceneInput {
    pub cover: Option<Handle<Image>>,
    /// Hide only the clear sleeve/contact while retaining its content and reflection.
    pub cover_visible: bool,
    pub palette: Palette,
    pub playing: bool,
    pub visible: bool,
    pub geometry: Geometry,
    pub reflection_size: UVec2,
    pub reflected_text: Vec<TextRun>,
    /// Empty in production when clear foreground text is owned by Bevy UI.
    pub foreground_text: Vec<TextRun>,
    /// Debug layer ablation; hosts normally leave both enabled.
    pub water: bool,
    pub reflection: bool,
}
impl Default for SceneInput {
    fn default() -> Self {
        Self {
            cover: None,
            cover_visible: true,
            palette: Palette::default(),
            playing: false,
            visible: true,
            geometry: Geometry::default(),
            reflection_size: UVec2::new(2048, 1024),
            reflected_text: Vec::new(),
            foreground_text: Vec::new(),
            water: true,
            reflection: true,
        }
    }
}

/// Normal map must be linear with a repeat sampler. Shader paths are relative
/// to the host AssetServer (`player/shaders/*.wesl`); no asset root is changed.
#[derive(Clone)]
pub struct SceneAssets {
    pub normal: Handle<Image>,
}

#[derive(Resource, Clone)]
pub struct SceneOutput {
    pub image: Handle<Image>,
    pub size: UVec2,
}
#[derive(Resource, Default, Clone, Copy, PartialEq, Eq)]
pub struct SceneActivity {
    pub needs_redraw: bool,
    /// Fallback manual interval for hosts without the completion/deadline
    /// handoff. Input and other redraw requests remain independent.
    pub frame_interval: Option<Duration>,
    /// Next manual sample on the real clock. Hosts with deadline support can
    /// retain the sampling phase across asynchronous capture completions.
    pub next_sample_at: Option<bevy::platform::time::Instant>,
    /// True when the stage pass is scheduled this frame (for host glass caches).
    pub changed: bool,
}
#[derive(Clone, Debug)]
pub struct CaptureStats {
    pub layer: &'static str,
    pub active: bool,
    pub generation: u64,
    pub passes: u64,
    pub pending: bool,
}
#[derive(Clone, Debug)]
pub struct SceneStats {
    pub water_size: UVec2,
    pub viewport: UVec2,
    pub source_cover: AssetId<Image>,
    pub captures: Vec<CaptureStats>,
    pub words: Vec<String>,
    pub settled: bool,
    pub activity: f32,
    pub cover_mix: f32,
    pub text_alpha: f32,
    pub clock: f32,
    pub reflection_clock: f32,
    pub rendered_clock: f32,
}
