//! 弹出层统一管理
//!
//! 全局 PopupLayer 挂在根节点下；任务子窗口可覆盖父任务并保留其内容。

use crate::ui::viewport::ViewportSize;
use bevy::prelude::*;
use bevy_flair::prelude::ClassList;
use ui_widget::{TapActivate, TaskDialogPanel, TaskDialogSurface, ThemeBackgroundColor, design_system as ds, tokens};

use crate::plugin::safe_area::KeyboardOcclusion;

/// 标记弹出层容器 Entity
#[derive(Component, Default, Clone)]
#[require(crate::ui::layout::OrdinarySkinScope)]
pub struct PopupLayer;

pub(crate) struct OrdinaryModal {
    pub root: Entity,
    pub slots: ds::DialogShell,
}

impl OrdinaryModal {
    pub(crate) fn close_button(&self, world: &mut World) {
        let label = world.resource::<crate::i18n::I18n>().t("close");
        let icon = world.resource::<crate::plugin::svg_icon::ResSvgIcons>().icons.x();
        let root = self.root;
        world.spawn((
            ChildOf(self.slots.header),
            Node::default(),
            ds::icon_button_bundle(label, icon, ds::ButtonKind::Ghost),
            bevy::ui_widgets::observe(move |_: On<TapActivate>, mut commands: Commands| {
                commands.trigger(ds::RequestClose { source: root });
            }),
        ));
    }
}

/// The standard panel owns its skin and accessible name. The caller supplies
/// title content, focus policy and actions. Covering a parent is opt-in below.
pub(crate) fn mount_standard_dialog(
    world: &mut World,
    host: Entity,
    opener: Entity,
    name: &str,
    label: String,
    class: &'static str,
    header: impl SceneList,
) -> Option<ds::MountedDialog> {
    let dialog = ds::mount_dialog(world, name, opener, label, header)?;
    world.entity_mut(dialog.root).insert((
        ChildOf(host),
        crate::ui::layout::OrdinarySkinScope,
        ClassList::new_with_classes(["barrier", "ly-standard-dialog-overlay"]),
    ));
    world
        .entity_mut(dialog.panel)
        .insert(ClassList::new_with_classes(["dialog", "ly-standard-dialog", class]));
    style_standard_page(world, dialog.slots);
    Some(dialog)
}

/// Extend the mounted slot without replacing the structure or skin classes.
pub(crate) fn dialog_slot<'w>(world: &'w mut World, slot: Entity, class: &'static str) -> EntityWorldMut<'w> {
    let mut slot = world.entity_mut(slot);
    slot.get_mut::<ClassList>()
        .expect("dialog slot has a class list")
        .add(class);
    slot
}

pub(crate) fn style_standard_page(world: &mut World, slots: ds::DialogShell) {
    for (slot, class) in [
        (slots.header, "ly-standard-dialog-header"),
        (slots.body, "ly-standard-dialog-body"),
        (slots.footer, "ly-standard-dialog-footer"),
    ] {
        dialog_slot(world, slot, class);
    }
}

pub(crate) fn ordinary_modal(
    world: &mut World,
    parent: Entity,
    opener: Entity,
    name: &str,
    title: String,
    description: Option<String>,
) -> Option<OrdinaryModal> {
    let layer = world
        .query_filtered::<Entity, With<PopupLayer>>()
        .single(world)
        .unwrap_or(parent);
    let ds::MountedDialog { root, slots, .. } =
        mount_standard_dialog(world, layer, opener, name, title.clone(), "ordinary-action-dialog", ())?;
    world.spawn((
        ChildOf(slots.header),
        ui_widget::dialog_heading_copy(title, description),
    ));
    cover_parent_dialog(world, root, parent, opener);
    Some(OrdinaryModal { root, slots })
}

/// A child dialog owns focus and dismissal. Keep the parent's scrim, scroll
/// position and form state. Both native dialog builders register ModalParts.
pub(crate) fn cover_parent_dialog(world: &mut World, root: Entity, parent: Entity, opener: Entity) {
    let Some(covered) = world.get::<ds::ModalParts>(parent).map(|parts| parts.dialog) else {
        return;
    };
    dialog_slot(world, root, "ordinary-nested-dialog-overlay");
    world.entity_mut(covered).insert(Visibility::Hidden);
    world.entity_mut(root).observe(
        move |_: On<Remove<ds::ModalParts>>,
              mut panels: Query<&mut Visibility>,
              overlays: Res<ds::OpenOverlays>,
              mut focus: ResMut<bevy::input_focus::InputFocus>| {
            if let Ok(mut visibility) = panels.get_mut(covered) {
                *visibility = Visibility::Inherited;
                // Native close returns focus one frame before despawn. The
                // hidden opener can only receive it once its panel is back.
                if overlays.top() == Some(parent) && focus.get().is_none() && panels.contains(opener) {
                    focus.set(opener, bevy::input_focus::FocusCause::Navigated);
                }
            }
        },
    );
}

pub(crate) fn submit_form_on_enter(
    button: Entity,
) -> impl FnMut(
    On<bevy::input_focus::FocusedInput<bevy::input::keyboard::KeyboardInput>>,
    Query<&bevy::text::EditableText>,
    Query<(), With<bevy::ui::InteractionDisabled>>,
    Commands,
) {
    move |mut event, inputs, disabled, mut commands| {
        if !matches!(event.input.key_code, KeyCode::Enter | KeyCode::NumpadEnter)
            || event.input.state != bevy::input::ButtonState::Pressed
            || event.input.repeat
            || !inputs
                .get(event.focused_entity)
                .is_ok_and(|input| !input.is_composing())
        {
            return;
        }
        event.propagate(false);
        if !disabled.contains(button) {
            commands.trigger(bevy::ui_widgets::Activate { entity: button });
        }
    }
}

/// A modal barrier whose dismissal is owned by the caller.
#[derive(Component)]
pub(crate) struct DialogViewport;

fn dialog_padding(edges: ds::OverlayViewportInsets, margin: f32, keyboard: f32) -> UiRect {
    UiRect {
        top: px(margin.max(edges.top)),
        bottom: px((margin + keyboard).max(edges.bottom)),
        left: px(margin.max(edges.left)),
        right: px(margin.max(edges.right)),
    }
}

pub struct PopupPlugin;
impl Plugin for PopupPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(
            PostUpdate,
            (layout_task_dialogs, layout_dialog_viewports).before(bevy::ui::UiSystems::Layout),
        );
        info!("PopupPlugin initialized");
    }
}

/// Presentation only: resizing never remounts the task or touches business state.
fn layout_task_dialogs(
    breakpoint: Option<Res<ViewportSize>>,
    insets: Option<Res<ds::OverlayViewportInsets>>,
    new_tasks: Query<(), Or<(Added<TaskDialogPanel>, Added<TaskDialogSurface>)>>,
    mut panels: Query<(&TaskDialogPanel, &mut Node)>,
    mut surfaces: Query<
        (Entity, &mut Node, &ThemeBackgroundColor),
        (With<TaskDialogSurface>, Without<TaskDialogPanel>),
    >,
    mut commands: Commands,
) {
    let resized = breakpoint.as_ref().is_some_and(|v| v.is_changed()) || !new_tasks.is_empty();
    if !resized && !insets.as_ref().is_some_and(|v| v.is_changed()) {
        return;
    }
    let mobile = breakpoint.is_some_and(|bp| *bp < ViewportSize::Medium);
    if resized {
        for (config, mut node) in &mut panels {
            let mut desired = node.clone();
            desired.width = if mobile {
                Val::Percent(100.0)
            } else {
                Val::Px(config.desktop_width)
            };
            desired.height = if mobile {
                Val::Percent(100.0)
            } else {
                Val::Px(config.desktop_height)
            };
            desired.max_width = Val::Percent(if mobile { 100.0 } else { 92.0 });
            desired.max_height = Val::Percent(if mobile { 100.0 } else { 80.0 });
            desired.min_height = Val::Px(0.0);
            desired.border_radius = BorderRadius::all(Val::Px(if mobile { 0.0 } else { 16.0 }));
            desired.border = UiRect::all(Val::Px(if mobile { 0.0 } else { 1.0 }));
            if *node != desired {
                *node = desired;
            }
        }
    }
    let padding = dialog_padding(insets.as_deref().copied().unwrap_or_default(), 0.0, 0.0);
    for (entity, mut node, background) in &mut surfaces {
        if node.padding != padding {
            node.padding = padding;
        }
        let token = if mobile {
            tokens::DIALOG_BG
        } else {
            tokens::DIALOG_OVERLAY
        };
        if background.0 != token {
            commands.entity(entity).insert(ThemeBackgroundColor(token));
        }
    }
}

fn layout_dialog_viewports(
    breakpoint: Option<Res<ViewportSize>>,
    keyboard: Option<Res<KeyboardOcclusion>>,
    insets: Option<Res<ds::OverlayViewportInsets>>,
    mut surfaces: Query<
        (&mut Node, Has<crate::ui::layout::OrdinarySkinScope>, Option<&ClassList>),
        (
            Or<(
                With<ui_widget::DialogOverlay>,
                With<DialogViewport>,
                With<ui_widget::design_system::ModalParts>,
            )>,
            Without<TaskDialogSurface>,
        ),
    >,
) {
    let keyboard = keyboard.as_ref().map_or(0.0, |k| k.0);
    let safe = insets.as_deref().copied().unwrap_or_default();
    let narrow = breakpoint.as_deref().copied().unwrap_or_default() < ViewportSize::Medium;
    for (mut node, ordinary_skin, classes) in &mut surfaces {
        let has = |name: &'static str| classes.is_some_and(|classes| classes.contains(name));
        let margin = if narrow && has("zone-details-barrier") {
            0.0
        } else if has("zone-collaboration-barrier") {
            16.0
        } else if has("zone-dialog-barrier") {
            12.0
        } else if ordinary_skin || has("ly-standard-dialog-overlay") {
            16.0
        } else {
            0.0
        };
        let padding = dialog_padding(safe, margin, keyboard);
        if node.padding != padding {
            node.padding = padding;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_modal_keeps_system_insets_and_avoids_keyboard() {
        let mut app = App::new();
        app.add_plugins(PopupPlugin).insert_resource(ds::OverlayViewportInsets {
            top: 30.0,
            left: 25.0,
            bottom: 24.0,
            ..default()
        });
        let surface = app
            .world_mut()
            .spawn((
                Node::default(),
                ui_widget::design_system::ModalParts {
                    dialog: Entity::PLACEHOLDER,
                },
                ClassList::new("barrier ly-standard-dialog-overlay"),
            ))
            .id();
        app.update();
        let padding = |app: &App| app.world().get::<Node>(surface).unwrap().padding;
        assert_eq!(
            padding(&app),
            UiRect::new(Val::Px(25.0), Val::Px(16.0), Val::Px(30.0), Val::Px(24.0))
        );
        app.insert_resource(KeyboardOcclusion(200.0));
        app.update();
        assert_eq!(padding(&app).bottom, Val::Px(216.0));
    }

    #[test]
    fn zone_and_legacy_dialogs_share_window_insets_on_narrow_screens() {
        let mut app = App::new();
        app.add_plugins(PopupPlugin)
            .insert_resource(ViewportSize::Small)
            .insert_resource(ds::OverlayViewportInsets {
                top: 30.0,
                left: 40.0,
                right: 22.0,
                bottom: 24.0,
            });
        let zone = app
            .world_mut()
            .spawn((
                Node::default(),
                ui_widget::DialogOverlay,
                ClassList::new("barrier player zone-dialog-barrier zone-details-barrier"),
            ))
            .id();
        let confirm = app
            .world_mut()
            .spawn((
                ChildOf(zone),
                Node::default(),
                ui_widget::DialogOverlay,
                ClassList::new("barrier player zone-dialog-barrier"),
            ))
            .id();
        let create = app.world_mut().spawn((Node::default(), DialogViewport)).id();
        let padding = |app: &App, entity| app.world().get::<Node>(entity).unwrap().padding;
        app.update();
        let safe = UiRect::new(px(40.0), px(22.0), px(30.0), px(24.0));
        for entity in [zone, confirm, create] {
            assert_eq!(padding(&app, entity), safe);
        }
        app.insert_resource(KeyboardOcclusion(200.0));
        app.update();
        assert_eq!(padding(&app, zone).bottom, px(200.0));
        assert_eq!(padding(&app, confirm).bottom, px(212.0));
        assert_eq!(padding(&app, create).bottom, px(200.0));
        app.insert_resource(KeyboardOcclusion::default());
        app.update();
        assert_eq!(padding(&app, create), safe);
    }

    #[test]
    fn task_resize_preserves_content_and_does_not_rewrite_idle_layout() {
        let mut app = App::new();
        app.add_plugins(PopupPlugin)
            .insert_resource(ViewportSize::Large)
            .insert_resource(ds::OverlayViewportInsets {
                top: 24.0,
                bottom: 20.0,
                ..default()
            });
        let overlay = app
            .world_mut()
            .spawn((ui_widget::dialog_overlay_bundle(), TaskDialogSurface))
            .id();
        let panel = app
            .world_mut()
            .spawn((ui_widget::task_dialog_panel_bundle(760.0, 720.0), ChildOf(overlay)))
            .id();
        let content = app.world_mut().spawn((Text::new("unsaved draft"), ChildOf(panel))).id();
        let compact = app
            .world_mut()
            .spawn(Node {
                width: Val::Px(320.0),
                ..default()
            })
            .id();
        app.update();
        assert_eq!(app.world().get::<Node>(panel).unwrap().width, Val::Px(760.0));
        app.insert_resource(ViewportSize::Compact);
        app.update();
        let node = app.world().get::<Node>(panel).unwrap();
        assert_eq!(node.width, Val::Percent(100.0));
        assert_eq!(node.max_height, Val::Percent(100.0));
        assert_eq!(app.world().get::<Node>(overlay).unwrap().padding.bottom, Val::Px(20.0));
        assert_eq!(
            app.world().get::<ThemeBackgroundColor>(overlay).unwrap().0,
            tokens::DIALOG_BG
        );
        assert_eq!(app.world().get::<Text>(content).unwrap().0, "unsaved draft");
        assert_eq!(app.world().get::<Node>(compact).unwrap().width, Val::Px(320.0));
        let changed = app.world().entity(panel).get_ref::<Node>().unwrap().last_changed();
        app.update();
        assert_eq!(
            app.world().entity(panel).get_ref::<Node>().unwrap().last_changed(),
            changed
        );
        app.insert_resource(ViewportSize::Large);
        app.update();
        assert_eq!(app.world().get::<Node>(panel).unwrap().width, Val::Px(760.0));
        assert_eq!(app.world().get::<Text>(content).unwrap().0, "unsaved draft");
    }
}
