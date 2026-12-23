//! Platform adapters own key/mouse input; the application owns UI Back priority.
use super::{
    back_navigation::handle_back_now,
    ui_redraw_burst::{UiRedrawBurst, request_ui_redraw_burst_now},
};
use crate::router_setup::PageNavigationSet;
use bevy::{prelude::*, window::PrimaryWindow};
use bevy_ui_router::prelude::PlatformBackRequested;

pub(crate) struct PlatformBackPlugin;

impl Plugin for PlatformBackPlugin {
    fn build(&self, app: &mut App) {
        #[cfg(any(test, target_os = "linux", target_os = "windows", target_os = "macos"))]
        app.add_plugins(bevy_ui_router::prelude::DesktopBackInputPlugin);
        #[cfg(any(test, target_os = "android"))]
        app.add_plugins(bevy_ui_router::prelude::AndroidBackInputPlugin);
        // The adapter is also installed for the startup error page, before the
        // main UI stack exists. These are the same redraw resources as normal UI.
        app.init_resource::<UiRedrawBurst>()
            .add_message::<bevy::window::RequestRedraw>()
            .add_systems(Update, handle_platform_back.after(PageNavigationSet::Published));
    }
}

fn handle_platform_back(
    mut requests: MessageReader<PlatformBackRequested>,
    windows: Query<&Window, With<PrimaryWindow>>,
    mut commands: Commands,
    mut burst: ResMut<UiRedrawBurst>,
    mut redraw: MessageWriter<bevy::window::RequestRedraw>,
) {
    let mut requested = false;
    for request in requests.read() {
        requested |= windows.get(request.window).is_ok_and(|window| window.focused);
    }
    if requested {
        commands.queue(|world: &mut World| {
            // At the root, keep the current surface alive on every platform.
            // Finishing the Android Activity leaves its frontend unable to resume.
            let _ = handle_back_now(world);
        });
        request_ui_redraw_burst_now(&mut burst, &mut redraw, "platform-back");
    }
}

#[cfg(test)]
mod tests;
