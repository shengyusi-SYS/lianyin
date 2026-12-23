//! Synthetic renderer/input fixture: no backend, configuration or music library.

#[cfg(all(debug_assertions, not(target_os = "android")))]
fn main() {
    use bevy::prelude::*;
    use bevy::ui_widgets::Button;
    use lianyin_frontend::ui_debug::UiDebugPlugin;

    App::new()
        .add_plugins(DefaultPlugins)
        .add_plugins(UiDebugPlugin)
        .add_systems(Startup, |mut commands: Commands| {
            commands.spawn(Camera2d);
            commands
                .spawn((
                    Name::new("debug-button"),
                    Button,
                    Node {
                        width: px(200),
                        height: px(100),
                        margin: UiRect::all(px(50)),
                        ..default()
                    },
                    BackgroundColor(Color::srgb(0.2, 0.4, 0.8)),
                ))
                .observe(|click: On<PointerClick>, mut commands: Commands| {
                    commands
                        .entity(click.entity)
                        .insert((Name::new("clicked-button"), BackgroundColor(Color::srgb(0.2, 0.8, 0.4))));
                });
        })
        .add_systems(
            Update,
            |keys: Res<ButtonInput<KeyCode>>, mut commands: Commands, buttons: Query<Entity, With<Button>>| {
                if keys.just_pressed(KeyCode::Space) {
                    for entity in &buttons {
                        commands.entity(entity).insert(Name::new("space-pressed-button"));
                    }
                }
            },
        )
        .add_systems(
            Update,
            |scroll: Res<bevy::input::mouse::AccumulatedMouseScroll>,
             mut commands: Commands,
             buttons: Query<Entity, With<Button>>| {
                if scroll.delta.y != 0.0 {
                    for entity in &buttons {
                        commands.entity(entity).insert(Name::new("scrolled-button"));
                    }
                }
            },
        )
        .run();
}

#[cfg(not(all(debug_assertions, not(target_os = "android"))))]
fn main() {
    eprintln!("ui_debug requires a desktop debug build");
}
