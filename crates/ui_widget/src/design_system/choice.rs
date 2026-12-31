//! Selectable dialog rows. Geometry belongs to the skin, action and availability
//! to the task. Arrow navigation follows the measured grid, including mixed groups.
use bevy::{
    input::{ButtonState, keyboard::KeyboardInput},
    input_focus::{
        FocusCause, FocusedInput, InputFocus,
        directional_navigation::{AutoNavigationConfig, FocusableArea},
        navigator::find_best_candidate,
    },
    math::CompassOctant,
    picking::Pickable,
    prelude::*,
    text::{EditableText, LineBreak},
    ui::{Checkable, InteractionDisabled},
};
use bevy_flair::prelude::ClassList;
use bevy_resvg::prelude::UiSvg;

use super::{ButtonKind, button_icon, button_root};

#[derive(Component)]
pub struct ChoiceItem;

/// Attach to the search field itself. EditableText may consume directional
/// input before a list-level observer sees it. Keep Left/Right for the caret.
pub fn choice_search_keys(
    results: Entity,
) -> impl FnMut(
    On<FocusedInput<KeyboardInput>>,
    Query<&EditableText>,
    Query<&Children>,
    Query<&ComputedNode, (With<ChoiceItem>, Without<InteractionDisabled>)>,
    ResMut<InputFocus>,
    Commands,
) {
    move |mut event, editors, children, choices, mut focus, mut commands| {
        let key = event.input.key_code;
        if event.input.state != ButtonState::Pressed
            || event.input.repeat
            || !matches!(key, KeyCode::ArrowDown | KeyCode::Enter | KeyCode::NumpadEnter)
            || !editors
                .get(event.focused_entity)
                .is_ok_and(|editor| !editor.is_composing())
        {
            return;
        }
        event.propagate(false);
        let Some(first) = children
            .iter_descendants(results)
            .find(|id| choices.get(*id).is_ok_and(|node| !node.is_empty()))
        else {
            return;
        };
        if key == KeyCode::ArrowDown {
            focus.set(first, FocusCause::Navigated);
        } else {
            commands.trigger(bevy::ui_widgets::Activate { entity: first });
        }
    }
}

pub fn choice_group() -> impl Bundle {
    (Node::default(), ClassList::new("ly-choice-grid"))
}

pub fn choice_button() -> impl Bundle {
    let (button, hovered, tab, mut classes) = button_root(ButtonKind::Ghost);
    classes.add("ly-choice");
    (button, hovered, tab, classes, Node::default(), ChoiceItem)
}

/// A labelled button with a trailing check. Checked is the only mutable state:
/// Bevy updates the accessible toggle and Flair paints the row and mark.
pub fn choice_option(label: String, content: impl Bundle, mark: UiSvg) -> impl Bundle {
    let (button, hovered, tab, mut classes) = button_root(ButtonKind::Ghost);
    classes.add("ly-choice-option");
    (
        button,
        hovered,
        tab,
        classes,
        ChoiceItem,
        Checkable,
        super::button_accessibility(label),
        children![content, (Name::new("choice-mark"), button_icon(mark))],
    )
}

pub fn choice_icon(icon: UiSvg) -> impl Bundle {
    (
        Node::default(),
        ClassList::new("ly-choice-icon"),
        Pickable::IGNORE,
        children![button_icon(icon)],
    )
}

pub fn choice_copy(label: String, hint: String) -> impl Bundle {
    (
        Node::default(),
        Pickable::IGNORE,
        ClassList::new("ly-choice-copy"),
        Children::spawn((
            Spawn((
                Text::new(label),
                Pickable::IGNORE,
                TextLayout::linebreak(LineBreak::WordOrCharacter),
                ClassList::new("ly-choice-title"),
            )),
            SpawnIter(
                (!hint.is_empty())
                    .then(|| {
                        (
                            Text::new(hint),
                            Pickable::IGNORE,
                            TextLayout::linebreak(LineBreak::WordOrCharacter),
                            ClassList::new("ly-choice-detail"),
                        )
                    })
                    .into_iter(),
            ),
        )),
    )
}

/// Observe on the body shared by all groups. Preserve horizontal caret motion
/// and leave composing text, embedded menus and disabled controls alone.
pub fn choice_navigation(
    mut event: On<FocusedInput<KeyboardInput>>,
    items: Query<
        (Entity, &ComputedNode, &UiGlobalTransform, Option<&EditableText>),
        (With<ChoiceItem>, Without<InteractionDisabled>),
    >,
    parents: Query<&ChildOf>,
    mut focus: ResMut<InputFocus>,
) {
    if event.input.state != ButtonState::Pressed {
        return;
    }
    let current = event.original_event_target();
    let Ok((_, node, transform, editor)) = items.get(current) else {
        return;
    };
    if editor.is_some_and(|value| value.is_composing()) {
        return;
    }
    let direction = match event.input.key_code {
        KeyCode::ArrowUp => CompassOctant::North,
        KeyCode::ArrowDown => CompassOctant::South,
        KeyCode::ArrowLeft if editor.is_none() => CompassOctant::West,
        KeyCode::ArrowRight if editor.is_none() => CompassOctant::East,
        _ => return,
    };
    let origin = FocusableArea {
        entity: current,
        position: transform.translation,
        size: node.size(),
    };
    let candidates: Vec<_> = items
        .iter()
        .filter(|(entity, node, _, _)| {
            !node.is_empty() && parents.iter_ancestors(*entity).any(|p| p == event.focused_entity)
        })
        .map(|(entity, node, transform, _)| FocusableArea {
            entity,
            position: transform.translation,
            size: node.size(),
        })
        .collect();
    if let Some(next) = find_best_candidate(&origin, direction, &candidates, &AutoNavigationConfig::default()) {
        focus.set(next, FocusCause::Navigated);
        event.propagate(false);
    }
}
