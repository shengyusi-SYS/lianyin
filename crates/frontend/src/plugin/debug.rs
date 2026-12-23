use bevy::prelude::*;

pub struct DebugPlugin;
impl Plugin for DebugPlugin {
    fn build(&self, app: &mut App) {
        app.insert_resource(ReportTimer(Timer::from_seconds(3.0, TimerMode::Repeating)))
            .add_systems(FixedUpdate, report_process)
            .add_systems(FixedPostUpdate, print_ui_position);
        info!("ReportPlugin initialized");
    }
}

#[derive(Resource)]
pub struct ReportTimer(pub Timer);

fn report_process(time: Res<Time<Fixed>>, mut timer: ResMut<ReportTimer>, _i: Local<i32>) {
    timer.0.tick(time.delta());
    if timer.0.just_finished() {
        // info!("{:} Reporting...", *i);
        // *i += 1;
    }
}

#[derive(Component)]
pub struct PositionMarker;

pub fn print_ui_position(
    ui_nodes: Query<(&GlobalTransform, &UiTransform, &Node), With<PositionMarker>>,
    time: Res<Time<Fixed>>,
    mut timer: Local<Option<Timer>>,
) {
    match &mut *timer {
        Some(t) => {
            t.tick(time.delta());
            if t.just_finished() {
                for (global_transform, ui_transform, _node) in &ui_nodes {
                    let pos = global_transform.translation();
                    let ui_pos = ui_transform.translation;
                    info!("Home button position: global({:?}), ui({:?}), size()", pos, ui_pos);
                }
            }
        }
        None => {
            *timer = Some(Timer::from_seconds(2.0, TimerMode::Repeating));
        }
    }
}
