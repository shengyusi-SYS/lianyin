//! Shared geometry for the two opaque quick panels. Native overlays retain
//! dismissal and focus ownership while the same content moves across layouts.
use super::*;
use bevy::ecs::system::SystemParam;
use bevy::input_focus::tab_navigation::TabGroup;
use bevy::ui_widgets::popover::PopoverAlign;
use bevy_flair::prelude::*;
use ui_widget::design_system::AnchoredPlacement;

#[derive(Component)]
pub(super) struct PanelHost {
    pub fullscreen: bool,
    host: Entity,
    opener: Entity,
}
impl PanelHost {
    pub fn new(host: Entity, opener: Entity) -> Self {
        Self {
            fullscreen: false,
            host,
            opener,
        }
    }
}
pub(super) fn rebind(world: &mut World, panel: Entity, host: Entity, opener: Entity) {
    let narrow = world
        .get::<PlayerAppearance>(host)
        .is_some_and(PlayerAppearance::is_narrow);
    if let Some(mut binding) = world.get_mut::<PanelHost>(panel) {
        binding.host = host;
        binding.opener = opener;
        binding.fullscreen = narrow;
    }
    if let Some(mut tabs) = world.get_mut::<TabGroup>(panel) {
        tabs.modal = narrow;
    }
    if let Some(mut transform) = world.get_mut::<UiTransform>(panel) {
        transform.translation = Val2::ZERO;
    }
    if let Some(mut classes) = world.get_mut::<ClassList>(panel) {
        if narrow {
            classes.add("is-fullscreen");
        } else {
            classes.remove("is-fullscreen");
        }
    }
    if narrow {
        world
            .entity_mut(panel)
            .remove::<AnchoredPlacement>()
            .insert(ChildOf(host));
    } else {
        world.entity_mut(panel).insert((placement(), ChildOf(opener)));
    }
}

pub(super) fn install(app: &mut App) {
    app.add_systems(
        Update,
        (responsive, sync_underlay_visibility)
            .chain()
            .after(layout::sync_player_page_pane_visibility)
            .before(lyrics::observe_lyrics_manual_scroll),
    );
}

// Fullscreen panels are opaque and responsive() reparents them to the page,
// away from their dock opener. Keep the cached scene/glass and layout resident,
// but don't draw the covered native content or scene underneath the panel.
#[derive(SystemParam)]
struct UnderlayVisibility<'w, 's> {
    panels: Query<'w, 's, (Entity, &'static PanelHost, &'static Visibility)>,
    underlays: Query<
        'w,
        's,
        &'static mut Visibility,
        (
            Or<(With<scene::Background>, With<PlayerPageContent>)>,
            Without<PanelHost>,
        ),
    >,
}

impl UnderlayVisibility<'_, '_> {
    fn sync(&mut self, closing: Option<Entity>) {
        let covered = self.panels.iter().any(|(entity, panel, visibility)| {
            Some(entity) != closing && panel.fullscreen && *visibility != Visibility::Hidden
        });
        let next = if covered {
            Visibility::Hidden
        } else {
            Visibility::Inherited
        };
        for mut visibility in &mut self.underlays {
            if *visibility != next {
                *visibility = next;
            }
        }
    }
}

fn sync_underlay_visibility(mut visibility: UnderlayVisibility) {
    visibility.sync(None);
}

/// Close has been admitted, but the overlay has not yet restored opener focus.
/// Exclude only that panel; other fullscreen panels still cover the underlays.
pub(super) fn prepare_close(world: &mut World, panel: Entity) {
    fn restore(In(panel): In<Entity>, mut visibility: UnderlayVisibility) {
        visibility.sync(Some(panel));
    }
    world
        .run_system_cached_with(restore, panel)
        .expect("underlay visibility uses only queries, without required resources");
}

pub(super) fn content_visible(content: Query<&Visibility, With<PlayerPageContent>>) -> bool {
    content.iter().all(|visibility| *visibility != Visibility::Hidden)
}
pub(super) fn placement() -> AnchoredPlacement {
    AnchoredPlacement {
        align: PopoverAlign::End,
        prefer_above: true,
        flip_alignment: true,
        gap: 12.0,
        margin: 16.0,
        ..default()
    }
}
fn responsive(
    keyboard: Option<Res<crate::plugin::safe_area::KeyboardOcclusion>>,
    appearances: Query<&PlayerAppearance>,
    mut panels: Query<(
        Entity,
        &mut PanelHost,
        &mut TabGroup,
        &mut UiTransform,
        &mut ClassList,
        Option<&ChildOf>,
        Has<super::queue_panel::QueuePanel>,
    )>,
    mut commands: Commands,
) {
    for (entity, mut panel, mut tabs, mut transform, mut classes, parent, queue) in &mut panels {
        let Ok(appearance) = appearances.get(panel.host) else {
            continue;
        };
        let fullscreen =
            appearance.is_narrow() || (queue && keyboard.as_ref().is_some_and(|keyboard| keyboard.0 > 0.0));
        if panel.fullscreen == fullscreen
            && parent.is_some_and(|parent| parent.parent() == if fullscreen { panel.host } else { panel.opener })
        {
            continue;
        }
        panel.fullscreen = fullscreen;
        tabs.modal = fullscreen;
        transform.translation = Val2::ZERO;
        if fullscreen {
            classes.add("is-fullscreen");
            commands
                .entity(entity)
                .remove::<AnchoredPlacement>()
                .insert(ChildOf(panel.host));
        } else {
            classes.remove("is-fullscreen");
            commands.entity(entity).insert((placement(), ChildOf(panel.opener)));
        }
    }
}
