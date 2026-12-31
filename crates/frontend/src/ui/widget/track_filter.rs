//! Focus, dismissal and editor reset for in-place track filters.
//! Queue and catalog surfaces keep their own data and matching rules.
use bevy::{
    input::{ButtonState, keyboard::KeyboardInput},
    input_focus::{FocusCause, FocusedInput, InputFocus},
    prelude::*,
};
use bevy_flair::prelude::ClassList;
use ui_widget::{
    TapActivate,
    design_system::{self as ds, ForeignOverlay},
};

/// A new query retires interactive results immediately. While typing, keep
/// the existing loading row until results or a different status replace it.
#[derive(Component)]
pub(crate) struct SearchLoadingContent;

impl SearchLoadingContent {
    pub(crate) fn shown(world: &World, container: Entity) -> bool {
        world
            .get::<Children>(container)
            .is_some_and(|children| matches!(children.as_ref(), [only] if world.get::<Self>(*only).is_some()))
    }
}

/// Reactive windows only need to wake once after the last keystroke.
#[derive(Component, Default)]
pub(crate) struct SearchDebounceTimer(Option<std::time::Instant>);

impl SearchDebounceTimer {
    pub fn clear(&mut self) {
        self.0 = None;
    }

    pub fn pending(&self) -> bool {
        self.0.is_some()
    }

    pub fn schedule(&mut self) {
        self.0 = Some(std::time::Instant::now() + std::time::Duration::from_millis(300));
    }

    pub fn ready(&mut self, demand: &mut ui_widget::UiUpdateDemand) -> bool {
        let Some(deadline) = self.0 else { return false };
        if std::time::Instant::now() < deadline {
            demand.wake_at(deadline);
            return false;
        }
        self.0 = None;
        true
    }
}

/// A labelled, single-line filter uses the same editing, selection, placeholder
/// and input-method behaviour as the other native fields.
pub(crate) fn editor(label: String, props: ui_widget::TextInputProps) -> impl Bundle {
    (ui_widget::dialog_input(props), input_label(label))
}

fn input_label(label: String) -> bevy::a11y::AccessibilityNode {
    let mut accessibility = accesskit::Node::new(accesskit::Role::TextInput);
    accessibility.set_label(label);
    bevy::a11y::AccessibilityNode(accessibility)
}

/// Catalog search and song filtering share one field. The queue has its own
/// compact toolbar but uses the same clear action and keyboard behaviour.
pub(crate) fn mount_catalog_field(
    world: &mut World,
    row: Entity,
    placeholder: String,
    clear_label: String,
    icons: &crate::plugin::svg_icon::SvgIconsArc,
) -> Entity {
    world.entity_mut(row).insert(ClassList::new("ly-search-box"));
    let editor = world
        .spawn((
            ChildOf(row),
            input_label(placeholder.clone()),
            ds::search_field(
                ui_widget::TextInputProps {
                    placeholder,
                    ..super::user_text_input::search()
                },
                icons.search(),
            ),
        ))
        .id();
    let clear = world
        .spawn((
            ChildOf(row),
            Name::new("search-field-clear"),
            ds::icon_button_bundle(clear_label, icons.x(), ds::ButtonKind::Ghost),
            ZIndex(1),
            Node {
                position_type: PositionType::Absolute,
                right: Val::ZERO,
                ..default()
            },
        ))
        .id();
    ui_widget::bind_clear_button(world, editor, clear);
    editor
}

#[derive(Component, Clone, Copy)]
pub(crate) struct TrackFilter {
    pub editor: Entity,
    pub row: Entity,
    pub opener: Entity,
}

impl TrackFilter {
    pub fn attach(world: &mut World, row: Entity, editor: Entity, opener: Entity) -> Self {
        ui_widget::focus::set_flex(world, row, false, opener);
        world.entity_mut(editor).observe(escape);
        // Back registers a global stacking layer. Lift the whole row so the
        // editor cannot intercept pointer hits intended for its clear button.
        world.entity_mut(row).observe(close);
        Self { editor, row, opener }
    }

    pub fn reset(self, world: &mut World) {
        ui_widget::clear_text_input(world, self.editor);
    }

    pub fn toggle(self, world: &mut World) {
        let Some(row) = world.get::<Node>(self.row) else {
            return;
        };
        let opening = row.display == Display::None;
        ui_widget::focus::set_flex(world, self.row, opening, self.opener);
        if !opening {
            self.reset(world);
        }
        if let Some(mut focus) = world.get_resource_mut::<InputFocus>() {
            focus.set(if opening { self.editor } else { self.opener }, FocusCause::Pressed);
        }
    }

    /// Only the visible, active surface may consume Back. Retained and
    /// preview pages keep their filter without taking keyboard ownership.
    pub fn sync_back(self, commands: &mut Commands, rows: &Query<(&Node, Has<ForeignOverlay>)>, current: bool) {
        let Ok((row, attached)) = rows.get(self.row) else {
            return;
        };
        let active = current && row.display != Display::None;
        if active == attached {
            return;
        }
        if active {
            commands.entity(self.row).insert(ForeignOverlay {
                return_focus: Some(self.opener),
                backdrop: None,
            });
        } else {
            commands.entity(self.row).remove::<ForeignOverlay>();
        }
    }
}

/// The native text editor releases focus on Escape. Close the surrounding
/// filter as well, through the same path as platform Back.
fn escape(mut event: On<FocusedInput<KeyboardInput>>, mut commands: Commands) {
    if event.input.key_code == KeyCode::Escape && event.input.state == ButtonState::Pressed && !event.input.repeat {
        event.propagate(false);
        commands.trigger(bevy::ui_widgets::RequestClose {
            source: event.event_target(),
        });
    }
}

fn close(mut ev: On<bevy::ui_widgets::RequestClose>, overlays: Query<&ForeignOverlay>, mut commands: Commands) {
    if let Ok(layer) = overlays.get(ev.event_target())
        && let Some(entity) = layer.return_focus
    {
        ev.propagate(false);
        commands.trigger(TapActivate { entity });
    }
}
