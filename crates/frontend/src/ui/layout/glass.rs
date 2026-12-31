//! The ordinary shell samples live UI. The full-screen dock samples the scene.
//! Both use the same camera and only replace materials on an optical change.
use super::{NAVIGATION_HEIGHT, ShellNavigationBar};
use crate::ui::{view::player::preferences::Preferences, viewport::ViewportSize};
use bevy::{ecs::system::SystemParam, prelude::*, window::RequestRedraw};
use bevy_liquid_glass::{
    GlassBackdrop, GlassBackdropRefresh, GlassBlurQuality, GlassNode, GlassShadow, GlassShape, GlassStyle,
};
use lianyin_share::structs::settings::{GlassOptics, ShellGlassSettings};
use ui_widget::{UiTheme, tokens};

#[derive(SystemParam)]
pub(crate) struct GlassView<'w, 's> {
    commands: Commands<'w, 's>,
    redraw: MessageWriter<'w, RequestRedraw>,
    camera: Query<'w, 's, (Entity, Option<&'static mut GlassBackdrop>), With<IsDefaultUiCamera>>,
    scale: Res<'w, UiScale>,
}

impl GlassView<'_, '_> {
    pub(crate) fn pane(&mut self, entity: Entity, old: Option<&GlassNode>, next: Option<GlassNode>) {
        match next {
            Some(node) if old.is_none_or(|old| old.style != node.style || old.shape != node.shape) => {
                self.commands.entity(entity).insert(node);
            }
            None if old.is_some() => {
                self.commands.entity(entity).remove::<GlassNode>();
            }
            _ => return,
        }
        self.redraw.write(RequestRedraw);
    }

    pub(crate) fn clear_backdrop(&mut self) {
        if let Ok((camera, Some(_))) = self.camera.single_mut() {
            self.commands.entity(camera).remove::<GlassBackdrop>();
        }
    }

    // The image handle is stable while its pixels change. Only a changed
    // scene needs a new on-demand blur. Live UI follows each rendered frame.
    pub(crate) fn backdrop(&mut self, blur: f32, image: Option<&Handle<Image>>, changed: bool) {
        let Ok((camera, current)) = self.camera.single_mut() else {
            return;
        };
        let blur_radius = blur * self.scale.0;
        let refresh = if image.is_some() {
            GlassBackdropRefresh::OnDemand
        } else {
            GlassBackdropRefresh::EveryFrame
        };
        let blur_quality = GlassBlurQuality::HalfResolution;
        if let Some(mut old) = current
            && old.source.as_ref() == image
            && old.blur_radius == blur_radius
            && old.blur_quality == blur_quality
            && old.refresh == refresh
        {
            if changed {
                old.set_changed();
            }
            return;
        }
        self.commands.entity(camera).insert(GlassBackdrop {
            source: image.cloned(),
            blur_radius,
            blur_quality,
            refresh,
        });
        self.redraw.write(RequestRedraw);
    }
}

pub(crate) fn style(optics: GlassOptics, surface: Color, unit: f32) -> GlassStyle {
    GlassStyle {
        refraction_thickness: optics.thickness * unit,
        refraction_distance: optics.distance * unit,
        dispersion: optics.dispersion,
        refractive_index: optics.ior,
        fresnel_strength: optics.fresnel,
        glare_strength: optics.glare,
        tint: surface.with_alpha(optics.opacity),
        ..default()
    }
}

#[derive(Component, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ShellGlassPane {
    Navigation,
    Playback,
}

impl ShellGlassPane {
    pub(crate) fn optics(self, settings: &ShellGlassSettings) -> GlassOptics {
        match self {
            Self::Navigation => settings.navigation,
            Self::Playback => settings.playback,
        }
    }

    pub(crate) fn optics_mut(self, settings: &mut ShellGlassSettings) -> &mut GlassOptics {
        match self {
            Self::Navigation => &mut settings.navigation,
            Self::Playback => &mut settings.playback,
        }
    }

    fn node(self, settings: &ShellGlassSettings, theme: &UiTheme, wide: bool) -> GlassNode {
        let base = style(self.optics(settings), theme.color(&tokens::BG_CARD), 1.);
        let (corner_radius, style) = match self {
            Self::Navigation => (
                NAVIGATION_HEIGHT * 0.5,
                GlassStyle {
                    fresnel_range: 18.,
                    glare_range: 14.,
                    shadow: GlassShadow {
                        color: Color::srgba(0., 0., 0., 0.16),
                        offset: Vec2::new(0., 5.),
                        blur: 18.,
                        spread: -8.,
                    },
                    ..base
                },
            ),
            Self::Playback => (
                if wide { 24. } else { 22. },
                GlassStyle {
                    shadow: GlassShadow {
                        color: Color::srgba(0., 0., 0., 0.24),
                        offset: Vec2::new(0., 8.),
                        blur: 28.,
                        spread: -14.,
                    },
                    ..base
                },
            ),
        };
        GlassNode {
            shape: GlassShape {
                corner_radius,
                roundness: 2.,
            },
            style,
        }
    }
}

/// Navigation supplies only the current lift and direction.
#[derive(Component, Default, Clone, Copy, PartialEq)]
pub(crate) struct LensLight {
    pub(super) lift: f32,
    pub(super) direction: f32,
}

impl LensLight {
    fn apply(&self, theme: &UiTheme, style: &mut GlassStyle, radius: f32) {
        // Keep the bend near the rim. The idle selection is just a light tint.
        style.smooth_refraction = true;
        style.refraction_thickness = (2. * style.refraction_thickness).min(radius * 0.5) * self.lift;
        style.tint = theme
            .color(&tokens::TEXT_PRIMARY)
            .with_alpha(0.08_f32.lerp(0.025, self.lift));
        if style.glare_strength > 0. {
            style.glare_angle = -45. + (self.direction * 0.5).to_degrees();
            style.glare_strength = style.glare_strength.max(0.2 * self.lift);
        }
        style.shadow = GlassShadow {
            color: Color::srgba_u8(27, 32, 48, 255).with_alpha(0.16 * self.lift),
            offset: Vec2::new(0., 3.),
            blur: 9.,
            spread: -3.,
        };
        // About one logical pixel at the default size, less as the lens settles.
        limit_refraction(style, style.refraction_thickness / 12.);
    }
}

/// Keep weak refraction unchanged and smoothly limit stronger shifts.
fn limit_refraction(style: &mut GlassStyle, max_shift: f32) {
    let peak = style.max_refraction_offset();
    let knee = max_shift * 0.5;
    if peak > knee {
        let ratio = knee / peak;
        style.refraction_distance *= ratio * (2. - ratio);
    }
}

pub(crate) fn sync_shell(
    mut view: GlassView,
    theme: Option<Res<UiTheme>>,
    preferences: Res<Preferences>,
    breakpoint: Option<Res<ViewportSize>>,
    panes: Query<(
        Entity,
        Ref<ShellGlassPane>,
        Has<ShellNavigationBar>,
        Option<Ref<LensLight>>,
        Ref<ComputedNode>,
        Option<&GlassNode>,
    )>,
) {
    let Some(theme) = theme else { return };
    if panes.is_empty() {
        view.clear_backdrop();
        return;
    }
    let refresh = preferences.is_changed() || theme.is_changed() || breakpoint.as_ref().is_some_and(|v| v.is_changed());
    let wide = breakpoint.as_deref().copied().unwrap_or_default() >= ViewportSize::Large;
    for (entity, pane, bottom_navigation, lens, size, old) in &panes {
        if old.is_some()
            && !refresh
            && !pane.is_changed()
            && !size.is_changed()
            && !lens.as_ref().is_some_and(|lens| lens.is_changed())
        {
            continue;
        }
        let mut node = pane.node(&preferences.shell_glass, &theme, wide);
        if *pane == ShellGlassPane::Navigation && !bottom_navigation {
            let radius = size.size().min_element() * size.inverse_scale_factor() * 0.5;
            if let Some(lens) = lens {
                lens.apply(&theme, &mut node.style, radius);
            } else {
                limit_refraction(&mut node.style, radius * 0.5);
            }
        }
        view.pane(entity, old, Some(node));
    }
    view.backdrop(preferences.shell_glass.blur, None, false);
}
