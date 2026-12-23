//! Shared lifecycle for the native and legacy Zone quick surfaces.
//! View/input ownership only; playback facts and command results keep their owners.
use super::{
    MobileZonePanel, NativeZoneSurface, RemoteQuickSeekDrag, ZonePopupPanel, handlers,
    native::{LocalSeekGesture, NativeProgressGesture},
};
use bevy::{
    input_focus::{FocusCause, InputFocus},
    prelude::*,
};
use ui_widget::design_system as ds;

/// A read belongs to one opening of this retained surface.
#[derive(Component, Default)]
pub(crate) struct SurfaceReadGeneration(pub u64);

pub(crate) fn shown(world: &World, entity: Entity) -> bool {
    world.get_entity(entity).is_ok()
        && std::iter::successors(Some(entity), |entity| {
            world.get::<ChildOf>(*entity).map(ChildOf::parent)
        })
        .all(|entity| {
            world
                .get::<Node>(entity)
                .is_none_or(|node| node.display != Display::None)
                && world.get::<Visibility>(entity) != Some(&Visibility::Hidden)
        })
}

pub(crate) fn cancel_input(world: &mut World, root: Entity) {
    let mut query = world.query::<&Children>();
    let children = query.query(world);
    let entities = std::iter::once(root)
        .chain(children.iter_descendants(root))
        .collect::<Vec<_>>();
    for entity in entities {
        if world.get::<bevy::ui_widgets::Slider>(entity).is_some() {
            if let Some(mut requests) = world.get_resource_mut::<crate::ui::widget::zone_volume::ZoneVolumeRequests>() {
                requests.cancel_source(entity);
            }
            ds::cancel_slider_interaction(world, entity);
            if let Ok(mut slider) = world.get_entity_mut(entity) {
                slider.remove::<(
                    handlers::ZonePopupProgressDragging,
                    RemoteQuickSeekDrag,
                    NativeProgressGesture,
                    LocalSeekGesture,
                )>();
            }
        }
    }
    if let Some(mut generation) = world.get_mut::<SurfaceReadGeneration>(root) {
        generation.0 += 1;
    }
}

pub(crate) fn retire_subtree(world: &mut World, root: Entity) {
    cancel_input(world, root);
    prepare_subtree_removal(world, root);
    if world.get_entity(root).is_ok() {
        world.despawn(root);
    }
}

#[cfg(test)]
pub(crate) fn hide_legacy(world: &mut World, panel: Entity) {
    cancel_input(world, panel);
    if let Some(opener) = world
        .get::<ui_widget::design_system::ForeignOverlay>(panel)
        .and_then(|overlay| overlay.return_focus)
        && !shown(world, opener)
        && let Some(mut overlay) = world.get_mut::<ui_widget::design_system::ForeignOverlay>(panel)
    {
        overlay.return_focus = None;
    }
    world
        .entity_mut(panel)
        .insert(bevy::input_focus::tab_navigation::TabNavigationDisabled(true));
    if let Some(mut node) = world.get_mut::<Node>(panel) {
        node.display = Display::None;
    }
    let backdrop = world
        .get::<ui_widget::design_system::ForeignOverlay>(panel)
        .and_then(|overlay| overlay.backdrop);
    set_backdrop(world, backdrop, false);
    world
        .entity_mut(panel)
        .remove::<ui_widget::design_system::ForeignOverlay>();
}

#[cfg(test)]
pub(super) fn set_backdrop(world: &mut World, backdrop: Option<Entity>, shown: bool) {
    let Some(backdrop) = backdrop else { return };
    if let Some(mut node) = world.get_mut::<Node>(backdrop) {
        node.display = if shown { Display::Flex } else { Display::None };
    }
    if let Ok(mut backdrop) = world.get_entity_mut(backdrop) {
        if shown {
            backdrop.remove::<Pickable>();
        } else {
            backdrop.insert(Pickable::IGNORE);
        }
    }
}

/// End a retired subtree's focus at its actual, still-visible surface.
fn prepare_subtree_removal(world: &mut World, subtree: Entity) {
    let Some(focused) = world.get_resource::<InputFocus>().and_then(InputFocus::get) else {
        return;
    };
    let ancestors = |entity| {
        std::iter::successors(Some(entity), |entity| {
            world.get::<ChildOf>(*entity).map(ChildOf::parent)
        })
    };
    if !ancestors(focused).any(|entity| entity == subtree) {
        return;
    }
    let panel = ancestors(subtree).skip(1).find(|entity| {
        world.get::<NativeZoneSurface>(*entity).is_some()
            || world.get::<ZonePopupPanel>(*entity).is_some()
            || world.get::<MobileZonePanel>(*entity).is_some()
    });
    if let Some(panel) = panel {
        let visible = shown(world, panel);
        if let Some(mut focus) = world.get_resource_mut::<InputFocus>() {
            if visible {
                focus.set(panel, FocusCause::Navigated);
            } else {
                focus.clear();
            }
        }
    }
}
