//! The application scale is shared by pages, dialogs and virtual lists.
//! Player zoom changes only the composition, never the scale of its overlays.
use super::safe_area::{KeyboardOcclusion, SafeAreaInsets};
use bevy::prelude::*;
use lianyin_share::structs::settings::UiScalePreference;

pub(crate) fn apply(world: &mut World, preference: UiScalePreference) -> anyhow::Result<()> {
    let next = preference.factor();
    let current = world
        .get_resource::<UiScale>()
        .ok_or_else(|| anyhow::anyhow!("missing application UI scale"))?
        .0;
    if current == next {
        return Ok(());
    }
    // Insets and keyboard occlusion are already expressed in logical units.
    let ratio = current / next;
    if let Some(mut insets) = world.get_resource_mut::<SafeAreaInsets>() {
        let mut scaled = *insets;
        for value in [
            &mut scaled.structural_top,
            &mut scaled.structural_right,
            &mut scaled.structural_bottom,
            &mut scaled.structural_left,
            &mut scaled.navigation_top,
            &mut scaled.navigation_right,
            &mut scaled.navigation_bottom,
            &mut scaled.navigation_left,
            &mut scaled.gesture_top,
            &mut scaled.gesture_right,
            &mut scaled.gesture_bottom,
            &mut scaled.gesture_left,
        ] {
            *value *= ratio;
        }
        insets.set_if_neq(scaled);
    }
    if let Some(mut keyboard) = world.get_resource_mut::<KeyboardOcclusion>() {
        let next = keyboard.0 * ratio;
        if keyboard.0 != next {
            keyboard.0 = next;
        }
    }
    world.resource_mut::<UiScale>().0 = next;
    Ok(())
}
