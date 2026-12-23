//! Responsive host for the shared Queue container. Overlay ownership is stable.
use super::*;
use crate::ui::view::playlist::{native, surface};
use bevy::input_focus::InputFocusVisible;
use bevy::ui_widgets::RequestClose;
use bevy_flair::prelude::*;
use ui_widget::design_system::{self as ds, ButtonKind};

#[derive(Component)]
pub(super) struct QueuePanel {
    container: Entity,
    body: Entity,
}
#[derive(Component, Clone, Default)]
struct Close;

pub(super) fn install(app: &mut App) {
    app.add_observer(open)
        .add_observer(close)
        .add_observer(closing)
        .add_systems(PostUpdate, fit_queue_above_keyboard.before(bevy::ui::UiSystems::Layout));
}
fn fit_queue_above_keyboard(
    keyboard: Option<Res<crate::plugin::safe_area::KeyboardOcclusion>>,
    insets: Option<Res<SafeAreaInsets>>,
    panels: Query<(&QueuePanel, &panel_host::PanelHost, &Visibility)>,
    mut bodies: Query<&mut Node>,
) {
    let keyboard = keyboard.as_deref().map_or(0.0, |keyboard| keyboard.0);
    let safe_bottom = insets
        .as_deref()
        .filter(|insets| insets.initialized)
        .map_or(0.0, |insets| insets.structural_bottom.max(insets.navigation_bottom));
    for (panel, host, visibility) in &panels {
        if *visibility == Visibility::Hidden {
            continue;
        }
        if let Ok(mut node) = bodies.get_mut(panel.body) {
            let padding = px(if host.fullscreen {
                keyboard.max(safe_bottom)
            } else {
                0.0
            });
            if node.padding.bottom != padding {
                node.padding.bottom = padding;
            }
        }
    }
}

fn open(
    ev: On<chrome::PanelRequested>,
    roots: Query<Entity, With<PlayerPageRoot>>,
    focus: Res<InputFocusVisible>,
    panels: Query<(Entity, &Visibility), With<QueuePanel>>,
    mut commands: Commands,
) {
    if ev.action != chrome::Action::Queue {
        return;
    }
    if let Some((source, _)) = panels.iter().find(|(_, visibility)| **visibility != Visibility::Hidden) {
        commands.trigger(RequestClose { source });
        return;
    }
    let Ok(host) = roots.single() else { return };
    let opener = ev.opener;
    let keyboard = focus.0;
    commands.queue(move |world: &mut World| {
        let i18n = world.resource::<I18n>().clone();
        let icons = world.resource::<ResSvgIcons>().icons.clone();
        let root = match world.spawn_scene(ds::popover(
            i18n.t("player-queue"),
            opener,
            panel_host::placement(),
            keyboard,
            (),
        )) {
            Ok(entity) => entity.id(),
            Err(error) => {
                error!(?error, "could not mount queue panel");
                return;
            }
        };
        let Some(body) = world.get::<ds::PopoverParts>(root).map(|parts| parts.body) else {
            return;
        };
        world.entity_mut(root).insert((
            ChildOf(opener),
            ClassList::new("ly-popover player-queue-panel compact-tracks"),
            Name::new("player-queue-panel"),
            ds::PopoverOnClose(panel_host::prepare_close),
        ));
        let container = world
            .spawn((Node::default(), ClassList::new("queue-container"), ChildOf(body)))
            .id();
        native::mount(
            world,
            container,
            bsn_list! {
                @ds::icon_button(i18n.t("close"),bsn_list!{@ds::svg_icon(icons.x())},ButtonKind::Ghost)
                Close Name::new("player-queue-close")
            },
        );
        world
            .entity_mut(root)
            .insert((QueuePanel { container, body }, panel_host::PanelHost::new(host, opener)));
        surface::initialize_playing_queue_surface(world, container, host);
    });
}
fn close(
    ev: On<ui_widget::TapActivate>,
    buttons: Query<(), With<Close>>,
    parents: Query<&ChildOf>,
    panels: Query<(), With<QueuePanel>>,
    mut commands: Commands,
) {
    if buttons.contains(ev.entity)
        && let Some(source) = parents
            .iter_ancestors::<ChildOf>(ev.entity)
            .find(|entity| panels.contains(*entity))
    {
        commands.trigger(RequestClose { source });
    }
}
fn closing(ev: On<Insert<Visibility>>, panels: Query<(&QueuePanel, &Visibility)>, mut commands: Commands) {
    if let Ok((panel, visibility)) = panels.get(ev.event_target())
        && *visibility == Visibility::Hidden
    {
        commands.entity(panel.container).remove::<surface::QueueSurfaceOwner>();
    }
}
