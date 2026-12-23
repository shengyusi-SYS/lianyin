//! Pure palette and presentation interpolation; no playback or fixture state.
use bevy::prelude::*;

#[derive(Resource, Clone, Copy, Debug)]
pub struct Appearance {
    pub glow_strength: f32,
    pub wave_strength: f32,
    pub wave_speed: f32,
    pub cover_transition_seconds: f32,
    pub environment_transition_seconds: f32,
    pub motion_fade_seconds: f32,
}
impl Default for Appearance {
    fn default() -> Self {
        Self {
            glow_strength: 0.26,
            wave_strength: 0.7,
            wave_speed: 0.45,
            cover_transition_seconds: 0.5,
            environment_transition_seconds: 1.25,
            motion_fade_seconds: 0.7,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Palette {
    pub base: LinearRgba,
    pub accent: LinearRgba,
    pub second: LinearRgba,
    pub shadow: LinearRgba,
    pub dark: f32,
}
fn mix(a: LinearRgba, b: LinearRgba, t: f32) -> LinearRgba {
    LinearRgba::new(
        a.red + (b.red - a.red) * t,
        a.green + (b.green - a.green) * t,
        a.blue + (b.blue - a.blue) * t,
        1.0,
    )
}
impl Default for Palette {
    fn default() -> Self {
        Self {
            base: LinearRgba::new(0.03, 0.04, 0.06, 1.0),
            accent: LinearRgba::new(0.15, 0.18, 0.23, 1.0),
            second: LinearRgba::new(0.06, 0.08, 0.12, 1.0),
            shadow: LinearRgba::BLACK,
            dark: 1.0,
        }
    }
}
impl Palette {
    pub(crate) fn interpolate(self, to: Self, t: f32) -> Self {
        Self {
            base: mix(self.base, to.base, t),
            accent: mix(self.accent, to.accent, t),
            second: mix(self.second, to.second, t),
            shadow: mix(self.shadow, to.shadow, t),
            dark: to.dark,
        }
    }
}
#[derive(Clone, Copy)]
pub(super) struct Visual {
    pub palette: Palette,
    pub clock: f32,
    pub reflection_clock: f32,
    pub activity: f32,
    pub cover_mix: f32,
    pub text_alpha: f32,
}
// Bevy owns the easing curve. The scene interpolates host presentation inputs.
fn ease(t: f32) -> f32 {
    EasingCurve::new(0.0, 1.0, EaseFunction::SineInOut).sample_clamped(t)
}
pub(super) struct Presentation {
    pub visual: Visual,
    palette_from: Palette,
    palette_to: Palette,
    color_progress: f32,
    image_progress: f32,
    text_progress: f32,
    activity_progress: f32,
}
impl Presentation {
    pub fn new(palette: Palette) -> Self {
        let image_progress = 1.0;
        Self {
            visual: Visual {
                palette,
                clock: 0.0,
                reflection_clock: 0.0,
                activity: 0.0,
                cover_mix: image_progress,
                text_alpha: 1.0,
            },
            palette_from: palette,
            palette_to: palette,
            color_progress: 1.0,
            image_progress,
            text_progress: 1.0,
            activity_progress: 0.0,
        }
    }
    pub fn update(
        &mut self,
        cover_changed: bool,
        text_changed: bool,
        palette: Palette,
        playing: bool,
        dynamic: bool,
        delta: f32,
        look: &Appearance,
    ) {
        if palette != self.palette_to {
            // Theme switches retain contrast immediately; album changes carry
            // their atmosphere over more slowly than the cover itself.
            if palette.dark != self.palette_to.dark {
                self.visual.palette = palette;
                self.palette_from = palette;
                self.color_progress = 1.0;
            } else {
                self.palette_from = self.visual.palette;
                self.color_progress = 0.0;
            }
            self.palette_to = palette;
        }
        if text_changed {
            self.text_progress = 0.0;
        }
        if cover_changed {
            self.image_progress = 0.0;
        }
        self.color_progress = (self.color_progress + delta / look.environment_transition_seconds.max(0.001)).min(1.0);
        self.visual.palette = self
            .palette_from
            .interpolate(self.palette_to, ease(self.color_progress));
        let image_target = 1.0;
        self.image_progress += (image_target - self.image_progress).clamp(
            -delta / look.cover_transition_seconds.max(0.001),
            delta / look.cover_transition_seconds.max(0.001),
        );
        self.visual.cover_mix = ease(self.image_progress);
        self.text_progress = (self.text_progress + delta / 0.28).min(1.0);
        self.visual.text_alpha = ease(self.text_progress);
        let target = if playing { 1.0 } else { 0.0 };
        self.activity_progress += (target - self.activity_progress).clamp(
            -delta / look.motion_fade_seconds.max(0.001),
            delta / look.motion_fade_seconds.max(0.001),
        );
        self.visual.activity = ease(self.activity_progress);
        // Water/reflection motion is ambient, independent of playback. Activity
        // still eases the cover bob; only the explicit dynamic setting freezes water.
        if dynamic {
            self.visual.reflection_clock += delta;
            self.visual.clock += delta * look.wave_speed;
        }
    }
    pub fn settled(&self) -> bool {
        self.color_progress == 1.0
            && self.image_progress == 1.0
            && self.text_progress == 1.0
            && (self.activity_progress == 0.0 || self.activity_progress == 1.0)
    }
}
