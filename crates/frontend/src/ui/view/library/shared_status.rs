use bevy::{prelude::*, ui_widgets::observe};
use ui_widget::{
    TapActivate,
    controls::spinner::{Spinner, spinner_sized},
    design_system::{self as ds, ButtonKind},
    focus, retained,
};

use super::super::browse_refresh;
use crate::ui::widget::empty_state::catalog_status_title;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::ui::view) enum ReadStatus {
    Loading,
    Empty,
    Failed,
}

#[derive(Component)]
pub(in crate::ui::view) struct SharedReadRetry;

pub(super) fn spawn_panel(
    world: &mut World,
    parent: Entity,
    label: impl Bundle,
    status: ReadStatus,
    retry: Option<(Entity, String)>,
) -> Entity {
    let panel = spawn_status(world, parent, label, 88.0);
    if let Some((owner, caption)) = retry {
        append_retry(world, panel, caption, move |world| {
            browse_refresh::request_refresh(world, owner)
        });
    }
    update_controls(world, panel, status);
    panel
}

pub(in crate::ui::view) fn spawn_status(
    world: &mut World,
    parent: Entity,
    label: impl Bundle,
    min_height: f32,
) -> Entity {
    world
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
            children![catalog_status_title(label)],
        ))
        .id()
}

pub(in crate::ui::view) fn append_retry(
    world: &mut World,
    panel: Entity,
    caption: String,
    retry: impl Fn(&mut World) + Send + Sync + Clone + 'static,
) -> Entity {
    world
        .spawn((
            ChildOf(panel),
            SharedReadRetry,
            ds::labelled_button(caption, ButtonKind::Secondary, None),
            observe(move |_: On<TapActivate>, mut commands: Commands| {
                let retry = retry.clone();
                commands.queue(move |world: &mut World| retry(world));
            }),
        ))
        .id()
}

pub(in crate::ui::view) fn update_controls(world: &mut World, panel: Entity, status: ReadStatus) {
    let spinner = retained::rows::<Spinner>(world, panel).next().map(|(entity, _)| entity);
    if let Some(spinner) = spinner {
        ds::set_flex_visible(world, spinner, status == ReadStatus::Loading);
    } else if status == ReadStatus::Loading {
        let spinner = world.spawn(spinner_sized(16.0, ())).id();
        world.entity_mut(panel).insert_children(0, &[spinner]);
    }
    let retry = retained::rows::<SharedReadRetry>(world, panel)
        .next()
        .map(|(entity, _)| entity);
    if let Some(retry) = retry {
        focus::set_flex(world, retry, status == ReadStatus::Failed, panel);
    }
}
