//! Parameter values and the lazily mounted editor within the control panel.
use super::super::layout::PlayerLayout;
use super::*;
use crate::plugin::svg_icon::SvgIconsArc;
use bevy::{picking::events::PointerCancel, ui::Pressed};

#[derive(Clone, Copy)]
pub(crate) enum GlassField {
    Thickness,
    Distance,
    Dispersion,
    Ior,
    Fresnel,
    Glare,
    Opacity,
}

impl GlassField {
    pub(super) const ALL: [Self; 7] = [
        Self::Thickness,
        Self::Distance,
        Self::Dispersion,
        Self::Ior,
        Self::Fresnel,
        Self::Glare,
        Self::Opacity,
    ];

    fn spec(self) -> (&'static str, f32, f32, f32, i32) {
        match self {
            Self::Thickness => ("player-glass-thickness", 0., 120., 1., 0),
            Self::Distance => ("player-glass-distance", 0., 1.5, 0.01, 2),
            Self::Dispersion => ("player-glass-dispersion", 0., 50., 1., 0),
            Self::Ior => ("player-glass-ior", 1., 2.5, 0.01, 2),
            Self::Fresnel => ("player-glass-fresnel", 0., 1., 0.01, 2),
            Self::Glare => ("player-glass-glare", 0., 1., 0.01, 2),
            Self::Opacity => ("player-glass-opacity", 0., 1., 0.01, 2),
        }
    }

    fn value_mut(self, optics: &mut GlassOptics) -> &mut f32 {
        match self {
            Self::Thickness => &mut optics.thickness,
            Self::Distance => &mut optics.distance,
            Self::Dispersion => &mut optics.dispersion,
            Self::Ior => &mut optics.ior,
            Self::Fresnel => &mut optics.fresnel,
            Self::Glare => &mut optics.glare,
            Self::Opacity => &mut optics.opacity,
        }
    }
}

#[derive(Component, Clone, Copy)]
pub(crate) enum Field {
    Glass(GlassTarget, GlassField),
    Blur,
    ShellBlur,
    Fps,
    Scale,
    PageScale(PlayerLayout),
}
impl Default for Field {
    fn default() -> Self {
        Self::Glass(GlassTarget::Fullscreen, GlassField::Thickness)
    }
}

#[derive(Component, Default, Clone, Copy)]
pub(super) struct ValueLabel(pub(super) Field);

impl Field {
    fn spec(self) -> (&'static str, f32, f32, f32, i32) {
        match self {
            Self::Glass(_, field) => field.spec(),
            Self::Blur => ("player-glass-blur", 1., 120., 1., 0),
            Self::ShellBlur => ("player-glass-shared-blur", 0., 120., 1., 0),
            Self::Fps => ("player-effects-fps", 1., 120., 1., 0),
            Self::Scale => ("player-effects-resolution", 10., 100., 5., 0),
            Self::PageScale(layout) => (
                match layout {
                    PlayerLayout::Portrait => "player-portrait-scale",
                    PlayerLayout::Landscape => "player-landscape-scale",
                },
                50.,
                125.,
                5.,
                0,
            ),
        }
    }
    fn slug(self) -> &'static str {
        let key = self.spec().0;
        key.strip_prefix("player-glass-")
            .or_else(|| key.strip_prefix("player-effects-"))
            .or_else(|| key.strip_prefix("player-"))
            .unwrap_or(key)
    }
    pub(super) fn value(self, preferences: &Preferences) -> f32 {
        let p = preferences.value;
        match self {
            Self::Glass(target, field) => *field.value_mut(&mut target.optics(preferences)),
            Self::Blur => p.glass.blur,
            Self::ShellBlur => preferences.shell_glass.blur,
            Self::Fps => p.effects.manual_fps as f32,
            Self::Scale => p.effects.resolution_percent as f32,
            Self::PageScale(layout) => layout.scale_percent(p) as f32,
        }
    }
    pub(super) fn set(self, preferences: &mut Preferences, v: f32) {
        let p = &mut preferences.value;
        match self {
            Self::Glass(target, field) => *field.value_mut(target.optics_mut(preferences)) = v,
            Self::Blur => p.glass.blur = v,
            Self::ShellBlur => preferences.shell_glass.blur = v,
            Self::Fps => p.effects.manual_fps = v.round() as u16,
            Self::Scale => p.effects.resolution_percent = v.round() as u8,
            Self::PageScale(layout) => layout.set_scale_percent(p, v.round() as u8),
        }
    }
    pub(super) fn disabled(self, p: PlayerPreferences) -> bool {
        match self {
            Self::Fps => p.effects.adaptive,
            Self::Glass(GlassTarget::Fullscreen, _) | Self::Blur => p.toolbar == PlayerToolbarStyle::Simple,
            _ => false,
        }
    }

    pub(super) fn format(self, preferences: &Preferences, i18n: &I18n) -> String {
        let value = self.value(preferences);
        match self {
            Self::Fps if preferences.value.effects.adaptive => i18n.t("settings-general-frame-rate-adaptive"),
            Self::Fps => format!("{value:.0} FPS"),
            Self::Scale | Self::PageScale(_) => format!("{value:.0}%"),
            _ => format!("{value:.precision$}", precision = self.spec().4 as usize),
        }
    }
}

#[derive(Component, Default, Clone)]
pub(crate) struct ParameterGroup {
    open_parameter: Option<Entity>,
}

#[derive(Component, Default, Clone, Copy)]
pub(super) struct Parameter(Field);

#[derive(Component, Default, Clone)]
struct ParameterControls;

/// The original value of an unfinished native slider gesture.
#[derive(Component, Default, Clone, Copy)]
pub(super) struct Preview(pub(super) Option<f32>);

pub(super) fn row(field: Field, p: &Preferences, icons: &SvgIconsArc, i18n: &I18n) -> impl Scene {
    let name = Name::new(format!("player-parameter-{}-disclosure-toggle", field.slug()));
    let label = i18n.t(field.spec().0);
    let value = field.format(p, i18n);
    bsn! {
        Parameter(field) Node::default() ClassList::new("player-field-group")
        template(|_| Ok(ui_widget::CollapsiblePanel { expanded:false }))
        Children [
            @disclosure_header(label, icons, name, bsn_list! {
                ValueLabel(field) Text(value) ClassList::new("player-field-value") Pickable::IGNORE
            })
            -- ParameterControls Node::default() ClassList::new("player-field-group")
            template(|_| Ok(ui_widget::CollapsibleContent))
        ]
    }
}

fn editor(field: Field, p: &Preferences, i18n: &I18n) -> impl SceneList {
    let (key, min, max, step, precision) = field.spec();
    let options = SliderOptions {
        label: i18n.t(key),
        step,
        precision,
    };
    let value = field.value(p);
    let name = Name::new(format!("player-parameter-{}", field.slug()));
    let reset = match field {
        Field::PageScale(layout) => Some(bsn! {
            @ds::button(i18n.t("player-page-scale-reset"),ButtonKind::Ghost)
            Reset::PageScale(layout) Name::new(format!("player-{}-reset", field.slug()))
        }),
        _ => None,
    };
    bsn_list! {
        @ds::slider_with_options(value,min,max,options) field name Preview::default()
        -- {reset}
    }
}

fn owner(world: &World, entity: Entity) -> Option<Entity> {
    std::iter::successors(Some(entity), |entity| {
        world.get::<ChildOf>(*entity).map(ChildOf::parent)
    })
    .find(|&entity| world.get::<ParameterGroup>(entity).is_some())
}

fn child_with<T: Component>(world: &World, parent: Entity) -> Option<Entity> {
    world
        .get::<Children>(parent)?
        .iter()
        .find(|&child| world.get::<T>(child).is_some())
}

pub(super) fn disclosure_changed(
    event: On<ui_widget::CollapsibleChanged>,
    rows: Query<&Parameter>,
    mut commands: Commands,
) {
    let Ok(&Parameter(field)) = rows.get(event.entity) else {
        return;
    };
    let row = event.entity;
    let expanded = event.expanded;
    commands.queue(move |world: &mut World| {
        let Some(owner) = owner(world, row) else { return };
        if !expanded {
            if let Some(mut panel) = world.get_mut::<ParameterGroup>(owner)
                && panel.open_parameter == Some(row)
            {
                panel.open_parameter = None;
                unmount_editor(world, row, None);
            }
            return;
        }
        let Some(body) = child_with::<ParameterControls>(world, row) else {
            return;
        };
        let previous = world
            .get_mut::<ParameterGroup>(owner)
            .and_then(|mut panel| panel.open_parameter.replace(row));
        if let Some(previous) = previous.filter(|&previous| previous != row) {
            if let Some(mut panel) = world.get_mut::<ui_widget::CollapsiblePanel>(previous) {
                panel.expanded = false;
            }
            unmount_editor(world, previous, None);
        }
        let prefs = world.resource::<Preferences>().clone();
        let i18n = world.resource::<I18n>().clone();
        let editor = editor(field, &prefs, &i18n);
        if let Err(error) = world.entity_mut(body).apply_scene(bsn! { Children [ {editor} ] }) {
            error!(?error, "could not build appearance parameter editor");
        }
    });
}

pub(super) fn close_section(world: &mut World, body: Entity, header: Entity) {
    if let Some(owner) = owner(world, body)
        && let Some(row) = world
            .get::<ParameterGroup>(owner)
            .and_then(|panel| panel.open_parameter)
        && world.get::<ChildOf>(row).map(ChildOf::parent) == Some(body)
    {
        if let Some(mut panel) = world.get_mut::<ParameterGroup>(owner) {
            panel.open_parameter = None;
        }
        unmount_editor(world, row, Some(header));
    }
    ui_widget::focus::leave_subtree(world, body, header);
}

pub(super) fn close_panel(world: &mut World, owner: Entity) {
    if let Some(row) = world
        .get::<ParameterGroup>(owner)
        .and_then(|panel| panel.open_parameter)
        && let Some(body) = child_with::<ParameterControls>(world, row)
    {
        cancel_editor(world, body);
    }
}

fn unmount_editor(world: &mut World, row: Entity, destination: Option<Entity>) {
    let Some(body) = child_with::<ParameterControls>(world, row) else {
        return;
    };
    cancel_editor(world, body);
    let header = destination.or_else(|| child_with::<ui_widget::CollapsibleHeader>(world, row));
    if let Some(header) = header {
        ui_widget::focus::leave_subtree(world, body, header);
    }
    world.entity_mut(body).despawn_children();
}

fn cancel_editor(world: &mut World, body: Entity) {
    if let Some(slider) = child_with::<Field>(world, body)
        && (world.get::<Pressed>(slider).is_some()
            || world.get::<Preview>(slider).is_some_and(|preview| preview.0.is_some()))
    {
        restore_preview(world, slider);
        ds::cancel_slider_interaction(world, slider);
    }
}

pub(super) fn cancel_preview(event: On<PointerCancel>, sliders: Query<(), With<Preview>>, mut commands: Commands) {
    let slider = event.entity;
    if sliders.contains(slider) {
        commands.queue(move |world: &mut World| restore_preview(world, slider));
    }
}

fn restore_preview(world: &mut World, slider: Entity) {
    if let Some(field) = world.get::<Field>(slider).copied()
        && let Some(previous) = world
            .get_mut::<Preview>(slider)
            .and_then(|mut preview| preview.0.take())
    {
        change(world, |preferences| field.set(preferences, previous), false);
    }
}
