//! Desktop shortcuts share the mounted player's buttons and final slider events.
use super::*;
use bevy::{input_focus::InputFocus, ui::InteractionDisabled, ui_widgets::Button, window::PrimaryWindow};
use ui_widget::{TapActivate, design_system::OpenOverlays};

#[derive(Component, Clone, Copy)]
pub(super) struct Binding(pub KeyCode);

pub(super) fn dispatch(
    keys: Option<Res<ButtonInput<KeyCode>>>,
    navigation: Option<Res<PageNavigationState>>,
    overlays: Option<Res<OpenOverlays>>,
    exit: Option<Res<crate::host_exit::HostExitUi>>,
    windows: Query<(Entity, &Window), With<PrimaryWindow>>,
    focus: Option<Res<InputFocus>>,
    buttons: Query<(), With<Button>>,
    lyric_views: Query<(), With<lyrics::PlayerLyricsViewport>>,
    parents: Query<&ChildOf>,
    controls: Query<
        (
            Entity,
            &InheritedVisibility,
            &ComputedNode,
            Option<&Binding>,
            Option<&chrome::Action>,
        ),
        (Or<(With<Binding>, With<chrome::Action>)>, Without<InteractionDisabled>),
    >,
    progress: Query<
        (Entity, &InheritedVisibility, &SliderValue, &PlayerPageProgressTotalMs),
        (
            With<PlayerPageProgress>,
            Without<InteractionDisabled>,
            Without<PlayerPageProgressDragging>,
        ),
    >,
    mut commands: Commands,
) {
    let (Some(keys), Some(navigation)) = (keys, navigation) else {
        return;
    };
    if keys.get_just_pressed().next().is_none()
        || keys.any_pressed([
            KeyCode::AltLeft,
            KeyCode::AltRight,
            KeyCode::ControlLeft,
            KeyCode::ControlRight,
            KeyCode::SuperLeft,
            KeyCode::SuperRight,
        ])
        || navigation.has_pending()
        || overlays.as_ref().is_some_and(|layers| layers.top().is_some())
        || exit.is_some_and(|exit| exit.active)
    {
        return;
    }
    let Some(page) = navigation
        .current()
        .filter(|page| page.route_id == R_PLAYER)
        .and_then(|page| page.instance())
    else {
        return;
    };
    let Ok((window_entity, window)) = windows.single() else {
        return;
    };
    if !window.focused || window.ime_enabled {
        return;
    }
    let belongs = |entity| parents.iter_ancestors(entity).any(|ancestor| ancestor == page);
    let focused = focus
        .as_deref()
        .and_then(InputFocus::get)
        .filter(|entity| *entity != window_entity);
    // Leave text, sliders and foreign focus owners in charge of their input.
    if focused.is_some_and(|entity| (!buttons.contains(entity) && !lyric_views.contains(entity)) || !belongs(entity)) {
        return;
    }
    if keys.any_just_pressed([KeyCode::ArrowLeft, KeyCode::ArrowRight]) {
        let Some((source, _, current, total)) = progress
            .iter()
            .find(|(entity, visible, _, total)| visible.get() && total.total_ms > 0 && belongs(*entity))
        else {
            return;
        };
        let step = if keys.any_pressed([KeyCode::ShiftLeft, KeyCode::ShiftRight]) {
            30_000.0
        } else {
            5_000.0
        };
        let sign = if keys.just_pressed(KeyCode::ArrowLeft) {
            -1.0
        } else {
            1.0
        };
        commands.trigger(ValueChange {
            source,
            value: (current.0 + sign * step * 100.0 / total.total_ms as f32).clamp(0.0, 100.0),
            is_final: true,
        });
        return;
    }
    for (entity, visible, node, binding, action) in &controls {
        if !visible.get() || node.size().min_element() <= 0.0 || !belongs(entity) {
            continue;
        }
        if action == Some(&chrome::Action::Volume) {
            let step = if keys.just_pressed(KeyCode::ArrowUp) {
                Some(5.0)
            } else if keys.just_pressed(KeyCode::ArrowDown) {
                Some(-5.0)
            } else if keys.just_pressed(KeyCode::KeyV) {
                None
            } else {
                continue;
            };
            commands.trigger(volume_panel::ChangeVolume { source: entity, step });
            return;
        }
        let key = match action {
            Some(chrome::Action::Cover) => KeyCode::Digit1,
            Some(chrome::Action::Lyrics) => KeyCode::Digit2,
            Some(chrome::Action::Zone) => KeyCode::KeyZ,
            _ => match binding {
                Some(binding) => binding.0,
                None => continue,
            },
        };
        if keys.just_pressed(key) && (key != KeyCode::Space || !focused.is_some_and(|entity| buttons.contains(entity)))
        {
            commands.trigger(TapActivate { entity });
            return;
        }
    }
}
