//! Compatibility activation event. Pointer qualification is installed once before
//! native Click dispatch; keyboard and programmatic activation remain independent.
pub use super::pointer_policy::DragGuard;
use bevy::prelude::*;
use bevy::ui_widgets::Activate;

/// Existing activation contract, forwarded without a second pointer guard.
#[derive(Copy, Clone, Debug, PartialEq, EntityEvent)]
pub struct TapActivate {
    pub entity: Entity,
}

fn forward_activate(event: On<Activate>, mut commands: Commands) {
    commands.trigger(TapActivate { entity: event.entity });
}

pub struct DragGuardPlugin;
impl Plugin for DragGuardPlugin {
    fn build(&self, app: &mut App) {
        super::pointer_policy::install(app);
        app.add_observer(forward_activate);
    }
}
