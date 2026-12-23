use std::time::{Duration, Instant};

use bevy::{prelude::*, window::RequestRedraw};

pub const DEFAULT_UI_REDRAW_BURST_FRAMES: u8 = 12;
const MAX_UI_REDRAW_BURST_DURATION: Duration = Duration::from_millis(500);

#[derive(Resource, Debug, Default)]
pub struct UiRedrawBurst {
    remaining_frames: u8,
    deadline: Option<Instant>,
    reason: Option<&'static str>,
}

impl UiRedrawBurst {
    pub fn is_active(&self) -> bool {
        self.remaining_frames > 0 && self.deadline.is_some_and(|deadline| Instant::now() <= deadline)
    }

    pub fn remaining_frames(&self) -> u8 {
        self.remaining_frames
    }

    pub fn reason(&self) -> Option<&'static str> {
        self.reason
    }

    fn clear(&mut self) {
        self.remaining_frames = 0;
        self.deadline = None;
        self.reason = None;
    }
}

pub fn request_ui_redraw_burst(burst: &mut UiRedrawBurst, reason: &'static str) {
    request_ui_redraw_burst_for_frames(burst, reason, DEFAULT_UI_REDRAW_BURST_FRAMES);
}

pub fn request_ui_redraw_burst_for_frames(burst: &mut UiRedrawBurst, reason: &'static str, frames: u8) {
    if frames == 0 {
        return;
    }

    burst.remaining_frames = burst.remaining_frames.max(frames);
    burst.deadline = Some(Instant::now() + MAX_UI_REDRAW_BURST_DURATION);
    burst.reason = Some(reason);
}

pub fn request_ui_redraw_burst_now(
    burst: &mut UiRedrawBurst,
    redraw: &mut MessageWriter<RequestRedraw>,
    reason: &'static str,
) {
    request_ui_redraw_burst(burst, reason);
    redraw.write(RequestRedraw);
}

pub fn drive_ui_redraw_burst_system(mut burst: ResMut<UiRedrawBurst>, mut redraw: MessageWriter<RequestRedraw>) {
    if !burst.is_active() {
        burst.clear();
        return;
    }

    redraw.write(RequestRedraw);
    burst.remaining_frames = burst.remaining_frames.saturating_sub(1);
    if burst.remaining_frames == 0 {
        burst.clear();
    }
}

pub struct UiRedrawBurstPlugin;

impl Plugin for UiRedrawBurstPlugin {
    fn build(&self, app: &mut App) {
        app.add_message::<RequestRedraw>()
            .init_resource::<UiRedrawBurst>()
            .add_systems(Update, drive_ui_redraw_burst_system);
    }
}

#[cfg(test)]
mod tests {
    use bevy::{app::Update, prelude::*, window::RequestRedraw};

    use super::{UiRedrawBurst, UiRedrawBurstPlugin, drive_ui_redraw_burst_system, request_ui_redraw_burst_for_frames};

    #[test]
    fn redraw_burst_requests_redraw_for_each_active_frame_then_exits() {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, UiRedrawBurstPlugin));

        app.world_mut().resource_scope(|_world, mut burst: Mut<UiRedrawBurst>| {
            request_ui_redraw_burst_for_frames(&mut burst, "test", 2);
        });

        let mut reader = app.world_mut().resource_mut::<Messages<RequestRedraw>>().get_cursor();

        app.update();
        let first_frame_count = reader.read(app.world().resource::<Messages<RequestRedraw>>()).count();

        app.update();
        let second_frame_count = reader.read(app.world().resource::<Messages<RequestRedraw>>()).count();

        app.update();
        let third_frame_count = reader.read(app.world().resource::<Messages<RequestRedraw>>()).count();

        assert_eq!(first_frame_count, 1);
        assert_eq!(second_frame_count, 1);
        assert_eq!(third_frame_count, 0);
        assert!(!app.world().resource::<UiRedrawBurst>().is_active());
    }

    #[test]
    fn request_extends_existing_shorter_burst() {
        let mut burst = UiRedrawBurst::default();

        request_ui_redraw_burst_for_frames(&mut burst, "short", 2);
        request_ui_redraw_burst_for_frames(&mut burst, "long", 5);

        assert_eq!(burst.remaining_frames(), 5);
        assert_eq!(burst.reason(), Some("long"));
    }

    #[test]
    fn drive_system_is_noop_when_burst_inactive() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .add_message::<RequestRedraw>()
            .init_resource::<UiRedrawBurst>()
            .add_systems(Update, drive_ui_redraw_burst_system);

        app.update();

        let mut reader = app.world_mut().resource_mut::<Messages<RequestRedraw>>().get_cursor();
        let redraw_count = reader.read(app.world().resource::<Messages<RequestRedraw>>()).count();

        assert_eq!(redraw_count, 0);
    }
}
