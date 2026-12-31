//! Slider geometry and input belong to the control. Consumers own value semantics.
use bevy::{
    a11y::AccessibilityNode,
    input_focus::tab_navigation::TabIndex,
    picking::{Pickable, hover::Hovered},
    prelude::*,
    ui::{LayoutConfig, UiSystems},
    ui_widgets::{Slider, SliderDragState, SliderRange, SliderThumb, SliderValue, TrackClick, ValueChange},
};
use bevy_flair::prelude::ClassList;

use crate::controls::scroll::ScrollGestureCapture;

mod input;
pub use input::{SliderInteractionEnd, cancel_slider_interaction};

/// BSN binds the two parts once. Layout never needs to walk descendants.
#[derive(Component, FromTemplate, Clone)]
#[require(Slider, input::PointerInteraction, ScrollGestureCapture)]
pub struct DesignSlider {
    pub fill: Entity,
    pub thumb: Entity,
}

#[derive(Component, Default, Clone)]
struct SliderFill;

/// Snap the visual fill to physical pixels during playback. Keep the exact
/// value for input, accessibility and the native thumb's hit rectangle.
#[derive(Component)]
pub struct SliderPixelSnap;

pub(super) fn install(app: &mut App) {
    input::install(app);
    app.add_observer(apply_slider_value).add_systems(
        PostUpdate,
        update_slider_pos
            .after(bevy_flair::style::StyleSystems::ApplyComputedProperties)
            .before(UiSystems::Layout),
    );
}

/// Subpixel layout keeps a moving thumb's physical diameter stable at fractional sizes.
pub fn slider(value: f32, start: f32, end: f32) -> impl Scene {
    let slider = Slider {
        track_click: TrackClick::Snap,
        ..default()
    };
    let range = SliderRange::new(start, end);
    let layout = LayoutConfig { use_rounding: false };
    bsn! {
        DesignSlider { fill: #Fill, thumb: #Thumb }
        slider SliderValue(value) range Hovered::default() TabIndex(0) layout Node::default()
        ClassList::new("ly-slider")
        Children [
            Node::default() ClassList::new("ly-slider-track") Pickable::IGNORE
            Children [#Fill SliderFill Node::default() ClassList::new("slider-fill") Pickable::IGNORE]
            --
            #Thumb SliderThumb Node::default() ClassList::new("ly-slider-thumb") Pickable::IGNORE
        ]
    }
}

/// Creation-time slider configuration. Runtime value, range, step, precision and
/// disabled state remain native components, so callers can update them in place.
#[derive(Clone, Debug)]
pub struct SliderOptions {
    pub label: String,
    pub step: f32,
    pub precision: i32,
}

/// A labelled slider with a keyboard step, decimal precision and a 44px hit area.
/// Patch `InteractionDisabled` to disable it. Observe native `ValueChange<f32>`;
/// its `is_final` distinguishes drag previews from release/keyboard commits.
/// `SliderValue` updates locally; business commands and acknowledgements belong
/// to the consumer. The `ly-slider-control` skin centers its track and thumb.
pub fn slider_with_options(value: f32, start: f32, end: f32, options: SliderOptions) -> impl Scene {
    use bevy::ui_widgets::{SliderPrecision, SliderStep};

    let mut accessibility = accesskit::Node::new(accesskit::Role::Slider);
    accessibility.set_label(options.label);
    let step = options.step;
    let precision = options.precision;
    bsn! {
        @slider(value, start, end)
        SliderStep(step) SliderPrecision(precision)
        AccessibilityNode(accessibility)
        Node { min_height: px(44) }
        ClassList::new("ly-slider ly-slider-control")
    }
}

fn update_slider_pos(
    sliders: Query<(
        &DesignSlider,
        &SliderValue,
        &SliderRange,
        &ComputedNode,
        Has<SliderPixelSnap>,
        &SliderDragState,
    )>,
    mut parts: Query<(&mut Node, &ComputedNode), Or<(With<SliderFill>, With<SliderThumb>)>>,
) {
    for (slider, value, range, track, snap, drag) in &sliders {
        let Ok([(mut fill, _), (mut thumb, knob)]) = parts.get_many_mut([slider.fill, slider.thumb]) else {
            continue;
        };
        let fraction = if range.span() > 0.0 {
            range.thumb_position(value.0).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let width = track.size().x;
        let visual = if snap && !drag.dragging && width > 0.0 {
            (fraction * width).round() / width
        } else {
            fraction
        };
        let filled = Val::Percent(visual * 100.0);
        if fill.width != filled {
            fill.width = filled;
        }
        let available = (width - knob.size().x).max(0.0) * track.inverse_scale_factor;
        let left = Val::Px(available * fraction);
        if thumb.left != left {
            thumb.left = left;
        }
    }
}

fn apply_slider_value(
    event: On<ValueChange<f32>>,
    sliders: Query<(&SliderValue, &SliderRange), With<DesignSlider>>,
    mut commands: Commands,
) {
    if let Ok((value, range)) = sliders.get(event.source) {
        let next = range.clamp(event.value);
        if value.0 != next {
            commands.entity(event.source).insert(SliderValue(next));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::scene::WorldSceneExt;

    #[test]
    fn pixel_snapped_track_does_not_dirty_layout_for_subpixel_value_updates() {
        let mut app = App::new();
        app.add_plugins((
            MinimalPlugins,
            bevy::asset::AssetPlugin::default(),
            bevy::scene::ScenePlugin,
        ))
        .add_systems(Update, update_slider_pos);
        let root = app.world_mut().spawn_scene(slider(10.0, 0.0, 100.0)).unwrap().id();
        app.world_mut().entity_mut(root).insert((
            SliderPixelSnap,
            ComputedNode {
                size: Vec2::new(600.0, 30.0),
                ..default()
            },
        ));
        let fill = app.world().get::<DesignSlider>(root).unwrap().fill;
        app.update();
        let first_layout = app.world().entity(fill).get_ref::<Node>().unwrap().last_changed();
        app.world_mut().entity_mut(root).insert(SliderValue(10.04));
        app.update();
        assert_eq!(
            app.world().entity(fill).get_ref::<Node>().unwrap().last_changed(),
            first_layout
        );
        assert_eq!(app.world().get::<SliderValue>(root).unwrap().0, 10.04);

        app.world_mut().entity_mut(root).insert(SliderValue(10.12));
        app.update();
        assert_ne!(
            app.world().entity(fill).get_ref::<Node>().unwrap().last_changed(),
            first_layout
        );
        assert_eq!(
            app.world().get::<Node>(fill).unwrap().width,
            Val::Percent(61.0 / 600.0 * 100.0)
        );
    }
}
