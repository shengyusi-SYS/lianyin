use super::*;
use bevy::{
    camera::visibility::VisibilityPlugin,
    input::{
        ButtonState, InputPlugin,
        keyboard::{Key, KeyboardInput},
    },
    input_focus::{FocusedInput, InputFocusPlugin, tab_navigation::TabNavigationPlugin},
    mesh::skinning::SkinnedMeshInverseBindposes,
    scene::{ScenePlugin, WorldSceneExt},
    window::PrimaryWindow,
};

#[test]
fn tab_from_pointer_open_popover_enters_its_controls() {
    // T2: the actual popover open lifecycle and Bevy's bubbling keyboard navigation,
    // with only the surrounding tab group and two synthetic controls.
    for modal in [true, false] {
        let mut app = App::new();
        app.add_plugins((
            MinimalPlugins,
            AssetPlugin::default(),
            ScenePlugin,
            VisibilityPlugin,
            InputPlugin,
            InputFocusPlugin,
            TabNavigationPlugin,
        ))
        .init_resource::<Assets<Mesh>>()
        .init_resource::<Assets<SkinnedMeshInverseBindposes>>()
        .init_resource::<OpenOverlays>()
        .add_observer(open_popover)
        .add_systems(PostUpdate, focus_popover.after(VisibilitySystems::VisibilityPropagate));
        let world = app.world_mut();
        let window = world.spawn((Window::default(), PrimaryWindow)).id();
        let page = world.spawn(TabGroup::default()).id();
        let opener = world.spawn((TabIndex(0), ChildOf(page))).id();
        let panel = world
            .spawn_scene(popover(
                "Test panel".into(),
                opener,
                default(),
                false,
                bsn_list! { Name::new("first") TabIndex(0) -- Name::new("last") TabIndex(0) },
            ))
            .unwrap()
            .insert((ChildOf(page), TabGroup { modal, ..default() }))
            .id();
        let body = world.get::<PopoverParts>(panel).unwrap().body;
        let [first, last] = **world.get::<Children>(body).unwrap() else {
            panic!("expected two tab stops");
        };
        app.update();

        let world = app.world_mut();
        assert_eq!(world.resource::<InputFocus>().get(), Some(panel));
        assert!(!world.resource::<InputFocusVisible>().0);
        world.trigger(FocusedInput::new(panel, tab_key(window), window));
        assert_eq!(world.resource::<InputFocus>().get(), Some(first), "modal={modal}");
        assert!(world.resource::<InputFocusVisible>().0);
        world.trigger(FocusedInput::new(first, tab_key(window), window));
        assert_eq!(world.resource::<InputFocus>().get(), Some(last));

        world.resource_mut::<InputFocus>().set(panel, FocusCause::Pressed);
        world.resource_mut::<ButtonInput<KeyCode>>().press(KeyCode::ShiftLeft);
        world.trigger(FocusedInput::new(panel, tab_key(window), window));
        assert_eq!(world.resource::<InputFocus>().get(), Some(last));
    }
}

fn tab_key(window: Entity) -> KeyboardInput {
    KeyboardInput {
        key_code: KeyCode::Tab,
        logical_key: Key::Tab,
        state: ButtonState::Pressed,
        text: None,
        repeat: false,
        window,
    }
}
