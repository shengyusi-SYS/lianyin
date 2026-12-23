use super::*;
use crate::router_setup::test_support::settle_navigation;

#[test]
fn back_policy_keeps_ui_priority_and_uses_current_router_pending_fact() {
    let dialog = BackTarget {
        kind: BackTargetKind::DialogOverlay,
        family: BackTargetFamily::DialogOverlay,
    };
    let private = BackTarget {
        kind: BackTargetKind::PrivatePopup,
        family: BackTargetFamily::CreateMusiclistDialog,
    };
    let history = BackTarget {
        kind: BackTargetKind::History,
        family: BackTargetFamily::RouterHistory,
    };
    let target = resolve_current_back_target(ResolveBackTargetInput {
        private_popup: Some(private),
        dialog_overlay: Some(dialog),
        router_pending: true,
        history: Some(history),
        ..default()
    });
    assert_eq!(target, private);
    let target = resolve_current_back_target(ResolveBackTargetInput {
        dialog_overlay: Some(dialog),
        router_pending: true,
        history: Some(history),
        ..default()
    });
    assert_eq!(target, dialog);
    let target = resolve_current_back_target(ResolveBackTargetInput {
        router_pending: true,
        history: Some(history),
        ..default()
    });
    assert_eq!(target.kind, BackTargetKind::NavigationBusy);
    assert_eq!(
        resolve_current_back_target(ResolveBackTargetInput {
            history: Some(history),
            ..default()
        }),
        history
    );
    assert_eq!(resolve_current_back_target(default()), BackTarget::NONE);
}

#[test]
fn back_closes_managed_child_without_despawning_its_parent() {
    // T2: actual dialog observer and shared Back owner, without platform IO.
    let mut app = App::new();
    app.add_plugins((MinimalPlugins, BackNavigationPlugin, ui_widget::DialogPlugin));
    let parent = app.world_mut().spawn(ui_widget::dialog_overlay_bundle()).id();
    let child = app
        .world_mut()
        .spawn((ui_widget::dialog_overlay_bundle(), ui_widget::ManagedDialogClose))
        .observe(|event: On<ui_widget::RequestDialogClose>, mut commands: Commands| {
            commands.entity(event.entity).insert(Visibility::Hidden);
        })
        .id();
    app.update();
    assert_eq!(handle_back_now(app.world_mut()), BackOutcome::DialogClosed);
    app.update();
    assert_eq!(app.world().get::<Visibility>(child), Some(&Visibility::Hidden));
    assert!(app.world().get_entity(parent).is_ok());
    assert_eq!(current_dialog_layer(app.world()), Some(parent));
}

#[test]
fn back_direct_page_entry_uses_parent_without_inventing_history() {
    // T2: production route publication and current application Back policy.
    let mut app = App::new();
    app.add_plugins((MinimalPlugins, TestNavigationPlugin, BackNavigationPlugin));
    app.update();
    push_page_fixture(app.world_mut(), R_SETTINGS_DATA, PageArgs::new());
    settle_navigation(&mut app);
    assert_eq!(app.world().resource::<PageNavigationState>().depth(), 1);
    assert_eq!(handle_back_now(app.world_mut()), BackOutcome::PagePrivateBack);
    settle_navigation(&mut app);
    let state = app.world().resource::<PageNavigationState>();
    assert_eq!(state.current().unwrap().route_id, R_SETTINGS);
    assert_eq!(state.depth(), 1);
}

fn design_overlay_app() -> App {
    let mut app = App::new();
    app.add_plugins((
        MinimalPlugins,
        bevy::window::WindowPlugin {
            primary_window: None,
            ..default()
        },
        bevy::asset::AssetPlugin::default(),
        bevy::scene::ScenePlugin,
        bevy::input::InputPlugin,
        bevy::input_focus::InputFocusPlugin,
        ui_widget::design_system::DesignSystemPlugin,
        TestNavigationPlugin,
        BackNavigationPlugin,
        ui_widget::DialogPlugin,
    ));
    app.finish();
    app.cleanup();
    app.update();
    push_page_fixture(app.world_mut(), R_HOME, PageArgs::new());
    settle_navigation(&mut app);
    push_page_fixture(app.world_mut(), R_PLAYER, PageArgs::new());
    settle_navigation(&mut app);
    app
}

fn open_design_panel(app: &mut App) -> (Entity, Entity) {
    use ui_widget::design_system as ds;
    let page = app
        .world()
        .resource::<PageNavigationState>()
        .current()
        .unwrap()
        .instance()
        .unwrap();
    let opener = app.world_mut().spawn((Node::default(), ChildOf(page))).id();
    let panel = app
        .world_mut()
        .spawn_scene(ds::popover("Queue".into(), opener, default(), false, ()))
        .unwrap()
        .insert(ChildOf(opener))
        .id();
    app.update();
    assert_eq!(app.world().resource::<ds::OpenOverlays>().top(), Some(panel));
    (opener, panel)
}

#[test]
fn back_design_panel_closes_before_player_route_and_restores_its_opener() {
    // T2: public DS scene -> application Back -> normal route publication.
    // No renderer, OS window or backend boundary is involved.
    use bevy::input_focus::InputFocus;
    use ui_widget::design_system as ds;
    let mut app = design_overlay_app();
    let (opener, panel) = open_design_panel(&mut app);
    handle_back_now(app.world_mut());
    app.update();
    assert_eq!(
        app.world()
            .resource::<PageNavigationState>()
            .current()
            .unwrap()
            .route_id,
        R_PLAYER,
        "Back closes the visible panel before navigating away",
    );
    assert_eq!(app.world().resource::<ds::OpenOverlays>().top(), None);
    assert!(!app.world().resource::<PageNavigationState>().has_pending());
    assert_eq!(app.world().resource::<InputFocus>().get(), Some(opener));
    assert!(
        app.world()
            .get::<Visibility>(panel)
            .is_none_or(|v| *v == Visibility::Hidden)
    );
    handle_back_now(app.world_mut());
    settle_navigation(&mut app);
    assert_eq!(
        app.world()
            .resource::<PageNavigationState>()
            .current()
            .unwrap()
            .route_id,
        R_HOME
    );
}

#[test]
fn back_legacy_dialog_inside_design_panel_preserves_parent_and_returns_focus() {
    use bevy::input_focus::{FocusCause, InputFocus};
    use ui_widget::design_system as ds;
    let mut app = design_overlay_app();
    let (_, panel) = open_design_panel(&mut app);
    let opener = app.world_mut().spawn((Node::default(), ChildOf(panel))).id();
    app.world_mut()
        .resource_mut::<InputFocus>()
        .set(opener, FocusCause::Pressed);
    let legacy = app.world_mut().spawn(ui_widget::dialog_overlay_bundle()).id();
    app.world_mut().flush();
    assert_eq!(
        app.world().resource::<InputFocus>().get(),
        Some(legacy),
        "a dialog loading its body asynchronously must already own Escape focus"
    );
    let field = app.world_mut().spawn((Node::default(), ChildOf(legacy))).id();
    app.world_mut()
        .resource_mut::<InputFocus>()
        .set(field, FocusCause::Navigated);
    app.update();
    assert_ne!(app.world().get::<Visibility>(panel), Some(&Visibility::Hidden));
    assert_eq!(app.world().resource::<ds::OpenOverlays>().top(), Some(legacy));
    assert!(app.world().get::<GlobalZIndex>(legacy).unwrap().0 > app.world().get::<GlobalZIndex>(panel).unwrap().0);
    handle_back_now(app.world_mut());
    app.update();
    assert!(app.world().get_entity(legacy).is_err());
    assert_eq!(app.world().resource::<ds::OpenOverlays>().top(), Some(panel));
    assert_eq!(app.world().resource::<InputFocus>().get(), Some(opener));
    assert_eq!(
        app.world()
            .resource::<PageNavigationState>()
            .current()
            .unwrap()
            .route_id,
        R_PLAYER
    );
    assert_ne!(app.world().get::<Visibility>(panel), Some(&Visibility::Hidden));
}
