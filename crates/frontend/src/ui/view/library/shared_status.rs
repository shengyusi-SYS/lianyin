use bevy::{prelude::*, ui_widgets::observe};
use bevy_flair::prelude::ClassList;
use ui_widget::{
    TapActivate, ThemeTextColor,
    controls::spinner::spinner_sized,
    design_system::{ButtonKind, touch_button},
    tokens,
};

use super::super::browse_refresh;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::ui::view) enum ReadStatus {
    Loading,
    Empty,
    Failed,
}

#[derive(Component)]
enum StatusControl {
    Spinner,
    Retry,
}

#[derive(Component)]
pub(in crate::ui::view) struct SharedReadRetry;

pub(in crate::ui::view) fn spawn_panel(
    world: &mut World,
    parent: Entity,
    label: impl Bundle,
    retry: Option<(Entity, String)>,
) -> Entity {
    let panel = spawn_status(world, parent, label, 88.0);
    if let Some((owner, caption)) = retry {
        append_retry(world, panel, caption, move |world| {
            browse_refresh::request_refresh(world, owner)
        });
        update_controls(world, panel, ReadStatus::Loading);
    }
    panel
}

pub(in crate::ui::view) fn spawn_status(
    world: &mut World,
    parent: Entity,
    label: impl Bundle,
    min_height: f32,
) -> Entity {
    let panel = world
        .spawn((
            ChildOf(parent),
            Node {
                flex_direction: FlexDirection::Column,
                justify_content: JustifyContent::Center,
                align_items: AlignItems::Center,
                min_height: px(min_height),
                padding: UiRect::axes(px(12), px(16)),
                row_gap: px(8),
                ..default()
            },
            children![
                (
                    StatusControl::Spinner,
                    Node {
                        display: Display::None,
                        ..default()
                    },
                    children![spinner_sized(16.0, ())],
                ),
                (
                    label,
                    TextFont {
                        font_size: FontSize::Px(15.0),
                        ..default()
                    },
                    TextLayout::justify(Justify::Center),
                    ThemeTextColor(tokens::TEXT_PRIMARY),
                    ClassList::new("ordinary-library-status-title"),
                ),
            ],
        ))
        .id();
    panel
}

pub(in crate::ui::view) fn append_retry(
    world: &mut World,
    panel: Entity,
    caption: String,
    retry: impl Fn(&mut World) + Send + Sync + Clone + 'static,
) -> Entity {
    let container = world
        .spawn((ChildOf(panel), StatusControl::Retry, Node::default()))
        .id();
    world
        .spawn((
            ChildOf(container),
            SharedReadRetry,
            touch_button(caption, ButtonKind::Secondary, None),
            observe(move |_: On<TapActivate>, mut commands: Commands| {
                let retry = retry.clone();
                commands.queue(move |world: &mut World| retry(world));
            }),
        ))
        .id()
}

pub(in crate::ui::view) fn update_controls(world: &mut World, panel: Entity, status: ReadStatus) {
    let Some(children) = world.get::<Children>(panel) else {
        return;
    };
    let controls: Vec<_> = children
        .iter()
        .filter_map(|child| {
            let visible = match world.get::<StatusControl>(child)? {
                StatusControl::Spinner => status == ReadStatus::Loading,
                StatusControl::Retry => status == ReadStatus::Failed,
            };
            Some((child, if visible { Display::Flex } else { Display::None }))
        })
        .collect();
    for (control, display) in controls {
        if let Some(mut node) = world.get_mut::<Node>(control)
            && node.display != display
        {
            node.display = display;
        }
    }
}
