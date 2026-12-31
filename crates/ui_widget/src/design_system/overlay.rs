//! Native popup/modal composition. Business confirmation remains in the consumer.
use bevy::{
    a11y::AccessibilityNode,
    app::PropagateOver,
    camera::visibility::VisibilitySystems,
    ecs::template::template,
    input::{ButtonState, keyboard::KeyboardInput},
    input_focus::{
        AcquireFocus, FocusCause, FocusedInput, InputFocus, InputFocusSystems, InputFocusVisible,
        tab_navigation::{NavAction, TabGroup, TabIndex, TabNavigation, TabNavigationDisabled},
    },
    picking::{Pickable, events::PointerPress, hover::Hovered, pointer::PointerButton},
    prelude::*,
    ui_widgets::{
        MenuAction, MenuButton, MenuEvent, MenuFocusState, MenuFocusSystem, MenuItem, MenuPopup, ModalDialogBarrier,
        RequestClose, observe, popover::PopoverAlign,
    },
};
use bevy_flair::prelude::*;

use super::AnchoredPlacement;

#[cfg(test)]
mod tests;

/// The shared overlay lifecycle. Layout and rendering can be installed separately.
pub struct OverlayPlugin;

impl Plugin for OverlayPlugin {
    fn build(&self, app: &mut App) {
        super::anchored_placement::install(app);
        app.init_resource::<OpenOverlays>()
            .add_observer(popup_event)
            .add_observer(close_modal)
            .add_observer(open_modal)
            .add_observer(open_popover)
            .add_observer(open_foreign)
            .add_observer(forget_foreign)
            .add_observer(close_popover)
            .add_observer(close_menu)
            .add_observer(register_dialog_overlay)
            .add_observer(close_dialog_overlay)
            .add_observer(outside_popover_press)
            .add_observer(forget_overlay::<DismissibleModal>)
            .add_observer(forget_overlay::<DismissiblePopover>)
            .add_observer(forget_overlay::<Popup>)
            .add_systems(Update, finish_close)
            .add_systems(PostUpdate, focus_opening_menu.before(MenuFocusSystem))
            .add_systems(
                PostUpdate,
                (
                    sync_foreign_visibility,
                    focus_current_choice,
                    focus_modal,
                    focus_popover.after(VisibilitySystems::VisibilityPropagate),
                    close_unfocused_popover,
                )
                    .chain()
                    .after(MenuFocusSystem)
                    .before(InputFocusSystems::FocusChangeEvents),
            );
    }
}

/// Open design-system layers, in opening order. This is only a close-target
/// registry, not a keyboard navigator. Native menu/modal behavior owns Escape.
/// Applications inspect `top()` before navigating Back, then send the same
/// native `RequestClose { source: top }` used by close buttons and Escape.
#[derive(Clone, Copy)]
struct OverlayEntry {
    owner: Entity,
    surface: Entity,
    backdrop: Option<Entity>,
}

#[derive(Resource, Default)]
pub struct OpenOverlays(Vec<OverlayEntry>);

impl OpenOverlays {
    pub fn top(&self) -> Option<Entity> {
        self.0.last().map(|entry| entry.owner)
    }

    fn open(&mut self, owner: Entity, surface: Entity, commands: &mut Commands) {
        self.open_with_backdrop(owner, surface, None, commands);
    }

    fn open_with_backdrop(
        &mut self,
        owner: Entity,
        surface: Entity,
        backdrop: Option<Entity>,
        commands: &mut Commands,
    ) {
        self.0.retain(|entry| entry.owner != owner);
        self.0.push(OverlayEntry {
            owner,
            surface,
            backdrop,
        });
        self.sync_z(commands);
    }

    fn contains(&self, owner: Entity) -> bool {
        self.0.iter().any(|entry| entry.owner == owner)
    }

    fn remove(&mut self, owner: Entity, commands: &mut Commands) {
        let old_len = self.0.len();
        self.0.retain(|entry| entry.owner != owner);
        if self.0.len() != old_len {
            self.sync_z(commands);
        }
    }

    fn sync_z(&self, commands: &mut Commands) {
        for (index, entry) in self.0.iter().enumerate() {
            let z = 300 + (index as i32 + 1) * 10;
            if let Some(backdrop) = entry.backdrop {
                commands.entity(backdrop).try_insert(GlobalZIndex(z));
            }
            commands
                .entity(entry.surface)
                .try_insert(GlobalZIndex(z + i32::from(entry.backdrop.is_some())));
        }
    }
}

/// Exclusive/deferred-world Back bridge. Returns whether a close request was
/// dispatched. The application must consume Back when true. Systems using
/// Commands can instead read `OpenOverlays::top()` and trigger `RequestClose`.
pub fn request_top_overlay_close(world: &mut World) -> bool {
    let Some(source) = world.get_resource::<OpenOverlays>().and_then(OpenOverlays::top) else {
        return false;
    };
    world.trigger(RequestClose { source });
    true
}

fn forget_overlay<T: Component>(event: On<Remove<T>>, mut overlays: ResMut<OpenOverlays>, mut commands: Commands) {
    overlays.remove(event.event_target(), &mut commands);
}

/// An independently managed surface joining the same draw/Back/focus order.
/// Its owner MUST handle native `RequestClose`, including its own busy policy.
/// This marker supplies no input handling or automatic business dismissal.
/// A separate backdrop is useful for an existing native menu; dialogs use None.
#[derive(Component, Clone)]
pub struct ForeignOverlay {
    pub return_focus: Option<Entity>,
    pub backdrop: Option<Entity>,
}

fn open_foreign(
    event: On<Add<ForeignOverlay>>,
    foreign: Query<(&ForeignOverlay, Option<&Visibility>)>,
    mut overlays: ResMut<OpenOverlays>,
    mut commands: Commands,
) {
    let owner = event.event_target();
    if let Ok((foreign, visibility)) = foreign.get(owner)
        && visibility != Some(&Visibility::Hidden)
    {
        overlays.open_with_backdrop(owner, owner, foreign.backdrop, &mut commands);
    }
}

fn restore_foreign_focus(
    owner: Entity,
    return_focus: Option<Entity>,
    overlays: &OpenOverlays,
    entities: &Query<Entity>,
    parents: &Query<&ChildOf>,
    popups: &Query<&Popup>,
    focus: &mut InputFocus,
) {
    if focus.get().is_some_and(|entity| {
        entities.contains(entity) && entity != owner && !parents.iter_ancestors(entity).any(|parent| parent == owner)
    }) {
        return;
    }
    let target = return_focus.filter(|entity| entities.contains(*entity)).or_else(|| {
        let parent = overlays.top()?;
        Some(popups.get(parent).map_or(parent, |popup| popup.trigger)).filter(|entity| entities.contains(*entity))
    });
    if let Some(target) = target {
        focus.set(target, FocusCause::Navigated);
    } else {
        focus.clear();
    }
}

fn forget_foreign(
    event: On<Remove<ForeignOverlay>>,
    foreign: Query<&ForeignOverlay>,
    mut overlays: ResMut<OpenOverlays>,
    entities: Query<Entity>,
    parents: Query<&ChildOf>,
    popups: Query<&Popup>,
    mut focus: ResMut<InputFocus>,
    mut commands: Commands,
) {
    let owner = event.event_target();
    let was_top = overlays.top() == Some(owner);
    let return_focus = foreign.get(owner).ok().and_then(|foreign| foreign.return_focus);
    overlays.remove(owner, &mut commands);
    if was_top {
        restore_foreign_focus(owner, return_focus, &overlays, &entities, &parents, &popups, &mut focus);
    }
}

// Business dialogs hide before their deferred deletion. Release their layer
// and restore focus before testing whether the underlying popover lost focus.
fn sync_foreign_visibility(
    foreign: Query<(Entity, &ForeignOverlay, Option<&Visibility>, Option<&Node>)>,
    mut overlays: ResMut<OpenOverlays>,
    entities: Query<Entity>,
    parents: Query<&ChildOf>,
    popups: Query<&Popup>,
    mut focus: ResMut<InputFocus>,
    mut commands: Commands,
) {
    for (owner, foreign, visibility, node) in &foreign {
        let hidden = visibility == Some(&Visibility::Hidden) || node.is_some_and(|node| node.display == Display::None);
        if hidden && overlays.contains(owner) {
            let was_top = overlays.top() == Some(owner);
            overlays.remove(owner, &mut commands);
            if was_top {
                restore_foreign_focus(
                    owner,
                    foreign.return_focus,
                    &overlays,
                    &entities,
                    &parents,
                    &popups,
                    &mut focus,
                );
            }
        } else if !hidden && !overlays.contains(owner) {
            overlays.open_with_backdrop(owner, owner, foreign.backdrop, &mut commands);
        }
    }
}

// Existing business dialogs retain their targeted close/busy policy. Native
// modal widgets provide focus/Escape; the DS registry owns their layer order.
fn register_dialog_overlay(
    event: On<Add<crate::DialogOverlay>>,
    native: Query<(), Or<(With<DismissibleModal>, With<DismissiblePopover>)>>,
    focus: Option<Res<InputFocus>>,
    parents: Query<&ChildOf>,
    popups: Query<&Popup>,
    menus: Query<&ForeignOverlay, With<bevy::ui_widgets::MenuPopup>>,
    mut commands: Commands,
) {
    let owner = event.event_target();
    let Some(focus) = focus else { return };
    if native.contains(owner) {
        return;
    }
    // A menu action may remove or hide its item immediately after opening the
    // dialog. Return to that menu's retained trigger rather than the item.
    let return_focus = focus.get().map(|focused| {
        std::iter::once(focused)
            .chain(parents.iter_ancestors(focused))
            .find_map(|entity| {
                popups
                    .get(entity)
                    .ok()
                    .map(|popup| popup.trigger)
                    .or_else(|| menus.get(entity).ok().and_then(|menu| menu.return_focus))
            })
            .unwrap_or(focused)
    });
    commands.entity(owner).remove::<bevy::ui_widgets::Button>().insert((
        ForeignOverlay {
            return_focus,
            backdrop: None,
        },
        TabIndex(-1),
    ));
    // Children may be constructed in the same spawn command, after this Add.
    commands.queue(move |world: &mut World| {
        let mut parents = world.query::<&ChildOf>();
        let parents = parents.query(world);
        let focused_inside = world.resource::<InputFocus>().get().is_some_and(|focused| {
            focused == owner || parents.iter_ancestors(focused).any(|ancestor| ancestor == owner)
        });
        // Some business dialogs load their body asynchronously. The barrier
        // already owns native Escape while that request is in flight.
        if !focused_inside && world.resource::<OpenOverlays>().top() == Some(owner) {
            world.resource_mut::<InputFocus>().set(owner, FocusCause::Navigated);
        }
    });
}

fn close_dialog_overlay(
    mut event: On<RequestClose>,
    overlays: Res<OpenOverlays>,
    foreign: Query<(), (With<ForeignOverlay>, With<crate::DialogOverlay>)>,
    mut commands: Commands,
) {
    let owner = event.event_target();
    if foreign.contains(owner) {
        event.propagate(false);
        if overlays.top() == Some(owner) {
            commands.trigger(crate::RequestDialogClose { entity: owner });
        }
    }
}

/// Parts of a popup. The scene constructors own both entities; callers may inspect
/// these refs or attach the same behavior to a more specialized scene structure.
#[derive(Component, FromTemplate, Clone)]
pub struct Popup {
    pub trigger: Entity,
    pub panel: Entity,
}

pub fn popup(trigger: impl SceneList, content: impl SceneList) -> impl Scene {
    bsn! {
        Node::default() ClassList::new("select-root") Popup {trigger:#Trigger,panel:#Panel}
        Children [
            #Trigger MenuButton Hovered::default() Node::default() TabIndex(0) ClassList::new("select")
            Children [{trigger}]
            -- #Panel @popup_panel(content)
        ]
    }
}

/// An icon-triggered menu for pages mounted from bundles. It uses the same
/// native menu actions and overlay order as scene-based popups.
pub fn action_menu(label: String, icon: bevy_resvg::prelude::UiSvg, content: impl SceneList) -> impl Bundle {
    mount_action_menu(label, icon, content, false)
}

pub fn compact_action_menu(label: String, icon: bevy_resvg::prelude::UiSvg, content: impl SceneList) -> impl Bundle {
    mount_action_menu(label, icon, content, true)
}

fn mount_action_menu(
    label: String,
    icon: bevy_resvg::prelude::UiSvg,
    content: impl SceneList,
    compact: bool,
) -> impl Bundle {
    let root_class = if compact {
        "ly-compact-action-menu"
    } else {
        "ly-action-menu"
    };
    let panel_class = if compact {
        "menu ly-action-menu-panel compact"
    } else {
        "menu ly-action-menu-panel"
    };
    let alignments: &[_] = if compact {
        &[PopoverAlign::End]
    } else {
        &[PopoverAlign::Start, PopoverAlign::End]
    };
    let (menu, node, classes, z, clip, placement) =
        menu_panel_components(alignments, ClassList::new(panel_class), Display::None);
    let scene = bsn! {
        Node { flex_shrink: 0.0 } ClassList::new(root_class) Popup { trigger: #Trigger, panel: #Panel }
        Children [
            #Trigger @super::icon_button(label, bsn_list!{@super::svg_icon(icon)}, super::ButtonKind::Ghost) MenuButton
            -- #Panel menu Visibility::Hidden node classes z clip placement crate::EnhancedScroll Children [{content}]
        ]
    };
    (
        Node::default(),
        Children::spawn(SpawnWith(move |children: &mut ChildSpawner| {
            let root = children.target_entity();
            if let Err(error) = children.world_mut().entity_mut(root).apply_scene(scene) {
                bevy::log::error!(%error, "could not mount action menu");
            }
        })),
    )
}

pub fn popup_panel(content: impl SceneList) -> impl Scene {
    bsn! { @popup_panel_base() Children [{content}] }
}

/// Use this base when the consumer declares local #Input/#List references.
/// Keep those children in the consumer scene so they share its template scope.
pub fn popup_panel_base() -> impl Scene {
    let (menu, node, classes, z, clip, placement) = menu_panel_components(
        &[PopoverAlign::Start, PopoverAlign::End],
        ClassList::new("menu"),
        Display::None,
    );
    bsn! {
        menu Visibility::Hidden node classes z clip placement crate::EnhancedScroll
    }
}

fn menu_panel_components(
    alignments: &[PopoverAlign],
    classes: ClassList,
    display: Display,
) -> (
    MenuPopup,
    Node,
    ClassList,
    GlobalZIndex,
    OverrideClip,
    AnchoredPlacement,
) {
    (
        MenuPopup::default(),
        Node {
            display,
            position_type: PositionType::Absolute,
            ..default()
        },
        classes,
        GlobalZIndex(300),
        OverrideClip,
        AnchoredPlacement {
            align: alignments[0],
            flip_alignment: alignments.len() > 1,
            ..default()
        },
    )
}

/// The native menu surface for actions mounted on demand, such as pooled rows.
/// The consumer supplies the opening state and registers its overlay.
pub fn menu_panel_root(align: PopoverAlign, mut classes: ClassList) -> impl Bundle {
    classes.add("menu");
    (
        menu_panel_components(&[align], classes, Display::Flex),
        crate::EnhancedScroll,
    )
}

fn menu_item_components(classes: ClassList) -> (MenuItem, Hovered, Node, TabIndex, ClassList) {
    (MenuItem, Hovered::default(), Node::default(), TabIndex(0), classes)
}

pub fn menu_item(content: impl SceneList) -> impl Scene {
    let (item, hover, node, tab, classes) = menu_item_components(ClassList::new("menu-item"));
    bsn! {
        item hover node tab classes
        Children [{content}]
    }
}

pub fn labelled_menu_item(label: String, destructive: bool) -> impl Bundle {
    let classes = if destructive {
        "menu-item button-danger"
    } else {
        "menu-item"
    };
    (
        menu_item_components(ClassList::new(classes)),
        children![(Text(label), Pickable::IGNORE, PropagateOver::<TextColor>::default())],
    )
}

fn popup_event(
    mut event: On<MenuEvent>,
    popups: Query<&Popup>,
    mut panels: Query<(&mut Visibility, &mut Node)>,
    mut focus: ResMut<InputFocus>,
    mut overlays: ResMut<OpenOverlays>,
    mut commands: Commands,
) {
    let Ok(popup) = popups.get(event.event_target()) else {
        return;
    };
    event.propagate(false);
    match event.action {
        MenuAction::Toggle | MenuAction::Open(_) => {
            let Ok((mut visible, mut node)) = panels.get_mut(popup.panel) else {
                return;
            };
            let open = matches!(event.action, MenuAction::Open(_)) || *visible != Visibility::Visible;
            let nav = match event.action {
                MenuAction::Open(nav) => nav,
                _ => NavAction::First,
            };
            *visible = if open { Visibility::Visible } else { Visibility::Hidden };
            // A hidden menu still contributes to its scroll ancestor's layout.
            node.display = if open { Display::Flex } else { Display::None };
            if open {
                overlays.open(event.event_target(), popup.panel, &mut commands);
            } else {
                overlays.remove(event.event_target(), &mut commands);
            }
            let state = if open {
                MenuFocusState::Opening(nav)
            } else {
                MenuFocusState::Closed
            };
            commands.entity(popup.panel).insert(state);
        }
        MenuAction::CloseAll => {
            overlays.remove(event.event_target(), &mut commands);
            if let Ok((mut visible, mut node)) = panels.get_mut(popup.panel) {
                *visible = Visibility::Hidden;
                node.display = Display::None;
            }
            commands.entity(popup.panel).insert(MenuFocusState::Closed);
        }
        MenuAction::FocusRoot => focus.set(popup.trigger, FocusCause::Navigated),
    }
}

// The pointer press dispatches both Activate and AcquireFocus. Move focus
// after both have settled, before Bevy closes a popup that lacks focus.
fn focus_opening_menu(
    overlays: Res<OpenOverlays>,
    popups: Query<&Popup>,
    states: Query<&MenuFocusState>,
    focus_visible: Option<Res<InputFocusVisible>>,
    mut focus: ResMut<InputFocus>,
) {
    let Some(popup) = overlays.top().and_then(|owner| popups.get(owner).ok()) else {
        return;
    };
    if !matches!(states.get(popup.panel), Ok(MenuFocusState::Opening(_)))
        || focus.get().is_some_and(|entity| entity != popup.trigger)
    {
        return;
    }
    let cause = if focus_visible.as_ref().is_some_and(|visible| visible.0) {
        FocusCause::Navigated
    } else {
        FocusCause::Pressed
    };
    focus.set(popup.panel, cause);
}

// Once Bevy opens a selector, focus its selected item when it has one.
fn focus_current_choice(
    menus: Query<(&MenuFocusState, &Children), Changed<MenuFocusState>>,
    choices: Query<&crate::SelectMenuItem, Without<bevy::ui::InteractionDisabled>>,
    focus_visible: Option<Res<InputFocusVisible>>,
    mut focus: ResMut<InputFocus>,
) {
    for (state, items) in &menus {
        if !matches!(state, MenuFocusState::Open) {
            continue;
        }
        let current = items
            .iter()
            .find(|&item| choices.get(item).is_ok_and(|choice| choice.selected));
        if let Some(item) = current
            && focus.get() != Some(item)
        {
            let cause = if focus_visible.as_ref().is_some_and(|visible| visible.0) {
                FocusCause::Navigated
            } else {
                FocusCause::Pressed
            };
            focus.set(item, cause);
        }
    }
}

fn close_menu(mut event: On<RequestClose>, menus: Query<&Popup>, overlays: Res<OpenOverlays>, mut commands: Commands) {
    let owner = event.event_target();
    if !menus.contains(owner) {
        return;
    }
    event.propagate(false);
    if overlays.top() == Some(owner) {
        commands.trigger(MenuEvent {
            source: owner,
            action: MenuAction::CloseAll,
        });
        commands.trigger(MenuEvent {
            source: owner,
            action: MenuAction::FocusRoot,
        });
    }
}

/// A dismissible surface. A form managing asynchronous results owns its
/// RequestClose; automatic dismissal is opt-in through this marker.
#[derive(Component, FromTemplate, Clone)]
pub struct DismissibleModal {
    pub return_focus: Entity,
}

/// Public handle for patching the modal surface's size, classes or accessible
/// label without relying on child indices. Present on the `modal` barrier root.
#[derive(Component, FromTemplate, Clone)]
pub struct ModalParts {
    pub dialog: Entity,
}

/// Nearest modal that can receive focus when one of its rows disappears.
pub fn containing_dialog(world: &World, subtree: Entity) -> Option<Entity> {
    std::iter::successors(Some(subtree), |entity| {
        world.get::<ChildOf>(*entity).map(ChildOf::parent)
    })
    .find_map(|entity| world.get::<ModalParts>(entity).map(|parts| parts.dialog))
}

pub fn leave_dialog_subtree(world: &mut World, subtree: Entity) {
    if let Some(dialog) = containing_dialog(world, subtree) {
        crate::focus::leave_subtree(world, subtree, dialog);
    }
}

/// The barrier owns the native tab group so even a loading surface can receive
/// Escape and keep subsequent Tab navigation within the modal.
#[derive(Component, FromTemplate, Clone, Default)]
#[require(ModalDialogBarrier, TabGroup::modal())]
pub struct ModalFocusScope;

/// The control that receives focus when a modal opens.
#[derive(Component)]
pub struct ModalInitialFocus(pub Entity);

/// Scroll viewport handle owned by `dialog_shell`. Its header and footer remain
/// outside this viewport. Use the existing ScrollToOffset API for positioning.
#[derive(Component, FromTemplate, Clone, Copy)]
pub struct DialogShell {
    pub header: Entity,
    pub body: Entity,
    pub footer: Entity,
}
#[derive(Component)]
struct Closing(u32);

/// An open, non-modal anchored panel. `return_focus` is its trigger, not its
/// positioning anchor. Removing this entity unregisters it from `OpenOverlays`.
#[derive(Component, FromTemplate, Clone)]
pub struct DismissiblePopover {
    pub return_focus: Entity,
    pub keyboard_focus: bool,
}

/// Opt-in retention for a business-owned popover, independent of close cleanup.
#[derive(Component, Clone, Copy, Default)]
pub struct RetainedPopover;

/// Synchronous business cleanup after close admission, before focus restoration
/// and hide. Applies to both retained and ordinary popovers. Cancel uncommitted
/// input and prepare the focus handoff here; do not commit input from this hook.
#[derive(Component, Clone, Copy)]
pub struct PopoverOnClose(pub fn(&mut World, Entity));

/// Reopen the same root with the actual activation's focus owner.
pub fn reopen_popover(world: &mut World, owner: Entity, opener: Entity, keyboard_focus: bool) -> bool {
    if world.get::<RetainedPopover>(owner).is_none() || world.get::<DismissiblePopover>(owner).is_none() {
        return false;
    }
    world
        .entity_mut(owner)
        .insert((
            DismissiblePopover {
                return_focus: opener,
                keyboard_focus,
            },
            Visibility::Inherited,
            TabNavigationDisabled(false),
            PendingPopoverFocus,
        ))
        .remove::<Closing>();
    if let Some(mut node) = world.get_mut::<Node>(owner) {
        node.display = Display::Flex;
    }
    world.resource_scope(|world, mut overlays: Mut<OpenOverlays>| {
        overlays.open(owner, owner, &mut world.commands());
    });
    true
}

#[derive(Component)]
struct PendingPopoverFocus;

/// Creates an already-open ordinary popover; the returned root IS the panel.
/// Attach it as `ChildOf(anchor)` for shared, viewport-bounded positioning. Keep
/// nested overlays under the originating panel/dialog to preserve focus ancestry
/// and local styles. A separately mounted modal must receive the same Styled /
/// InlineStyle projection from its caller.
///
/// Keyboard opening focuses the first focusable descendant; pointer opening
/// focuses only the panel root. Escape uses native barrier RequestClose behavior
/// without adding ModalDialog or trapping Tab. Outside press/focus closes only
/// the top layer. A press on the opener leaves toggling to its click handler.
/// Close buttons and Back send `RequestClose` to this root.
/// Node, ClassList, placement and accessibility may be patched by the caller.
/// Put padding/background on `ly-popover-body`; the outer root is the native
/// dismissal boundary and should have no uncovered interactive padding.
/// Stable content reference for business-owned popover bodies.
#[derive(Component, FromTemplate, Clone)]
pub struct PopoverParts {
    pub body: Entity,
}

pub fn popover(
    label: String,
    opener: Entity,
    placement: AnchoredPlacement,
    keyboard_focus: bool,
    content: impl SceneList,
) -> impl Scene {
    let mut accessibility = accesskit::Node::new(accesskit::Role::Dialog);
    accessibility.set_label(label);
    bsn! {
        Node { position_type: PositionType::Absolute }
        ClassList::new("ly-popover") OverrideClip
        placement
        AccessibilityNode(accessibility) TabGroup::default() TabIndex(-1)
        ModalDialogBarrier
        on(enter_popover_controls)
        DismissiblePopover { return_focus: opener, keyboard_focus }
        PopoverParts { body: #Body }
        Children [
            #Body Node { width: percent(100), height: percent(100), min_height: px(0), flex_grow: 1.0 }
            ClassList::new("ly-popover-body")
            on(stop_body_press)
            Children [{content}]
        ]
    }
}

// The native barrier handles Escape on the root. Body presses must not bubble
// into its outside-click handler; ordinary child controls still receive them.
fn stop_body_press(mut event: On<PointerPress>) {
    event.propagate(false);
}

fn open_popover(event: On<Add<DismissiblePopover>>, mut overlays: ResMut<OpenOverlays>, mut commands: Commands) {
    let owner = event.event_target();
    overlays.open(owner, owner, &mut commands);
    commands.entity(owner).insert(PendingPopoverFocus);
}

fn open_modal(event: On<Add<DismissibleModal>>, mut overlays: ResMut<OpenOverlays>, mut commands: Commands) {
    let owner = event.event_target();
    overlays.open(owner, owner, &mut commands);
}

fn focus_modal(
    opened: Query<(&ModalParts, Option<&ModalInitialFocus>), Added<ModalFocusScope>>,
    overlays: Res<OpenOverlays>,
    parents: Query<&ChildOf>,
    navigation: TabNavigation,
    focus_visible: Option<Res<InputFocusVisible>>,
    mut focus: ResMut<InputFocus>,
) {
    let Some(root) = overlays.top() else { return };
    let Ok((parts, initial)) = opened.get(root) else { return };
    let initial = initial
        .map(|target| target.0)
        .filter(|target| parents.iter_ancestors(*target).any(|parent| parent == root));
    if initial.is_none()
        && focus
            .get()
            .is_some_and(|entity| parents.iter_ancestors(entity).any(|parent| parent == root))
    {
        return;
    }
    let target = initial.unwrap_or_else(|| navigation.initialize(root, NavAction::First).unwrap_or(parts.dialog));
    let cause = if focus_visible.is_some_and(|visible| visible.0) {
        FocusCause::Navigated
    } else {
        FocusCause::Pressed
    };
    focus.set(target, cause);
}

fn focus_popover(
    panels: Query<(Entity, &DismissiblePopover), With<PendingPopoverFocus>>,
    overlays: Res<OpenOverlays>,
    navigation: TabNavigation,
    mut focus: ResMut<InputFocus>,
    mut commands: Commands,
) {
    for (entity, panel) in &panels {
        if overlays.top() == Some(entity) {
            let target = if panel.keyboard_focus {
                popover_tab_target(&navigation, entity, NavAction::First).unwrap_or(entity)
            } else {
                entity
            };
            let cause = if panel.keyboard_focus {
                FocusCause::Navigated
            } else {
                FocusCause::Pressed
            };
            focus.set(target, cause);
        }
        commands.entity(entity).remove::<PendingPopoverFocus>();
    }
}

fn enter_popover_controls(
    mut event: On<FocusedInput<KeyboardInput>>,
    navigation: TabNavigation,
    keys: Res<ButtonInput<KeyCode>>,
    mut focus: ResMut<InputFocus>,
    mut visible: ResMut<InputFocusVisible>,
) {
    let key = &event.input;
    let root = event.event_target();
    if root != event.original_event_target()
        || key.key_code != KeyCode::Tab
        || key.state != ButtonState::Pressed
        || key.repeat
    {
        return;
    }
    let direction = if keys.any_pressed([KeyCode::ShiftLeft, KeyCode::ShiftRight]) {
        NavAction::Last
    } else {
        NavAction::First
    };
    if let Some(target) = popover_tab_target(&navigation, root, direction) {
        event.propagate(false);
        focus.set(target, FocusCause::Navigated);
        visible.0 = true;
    }
}

fn popover_tab_target(navigation: &TabNavigation, root: Entity, direction: NavAction) -> Option<Entity> {
    // From the root itself, Bevy's normal navigation only looks at ancestor groups.
    // Enter this subtree first; its real tab group handles navigation from each child.
    navigation
        .navigate_internal(None, direction, Some((root, &TabGroup::modal())))
        .ok()
}

fn outside_popover_press(
    event: On<PointerPress>,
    overlays: Res<OpenOverlays>,
    panels: Query<&DismissiblePopover>,
    parents: Query<&ChildOf>,
    mut commands: Commands,
) {
    if event.entity != event.original_event_target() || event.button != PointerButton::Primary {
        return;
    }
    let Some(top) = overlays.top() else { return };
    let Ok(panel) = panels.get(top) else { return };
    if !std::iter::once(event.entity)
        .chain(parents.iter_ancestors(event.entity))
        .any(|entity| entity == top || entity == panel.return_focus)
    {
        commands.trigger(RequestClose { source: top });
    }
}

fn close_unfocused_popover(
    overlays: Res<OpenOverlays>,
    panels: Query<&DismissiblePopover>,
    pressed: Query<(), With<bevy::ui::Pressed>>,
    parents: Query<&ChildOf>,
    mut focus: ResMut<InputFocus>,
    mut commands: Commands,
) {
    let Some(top) = overlays.top() else { return };
    let Ok(panel) = panels.get(top) else { return };
    // Recycling a focused list slot clears focus. Keep Back and Tab on the
    // surface. An actual outside press is handled by outside_popover_press.
    let Some(target) = focus.get() else {
        focus.set(top, FocusCause::Pressed);
        return;
    };
    // Pointer focus moves on press, before the opener can toggle on release.
    if target == panel.return_focus && pressed.contains(target) {
        return;
    }
    if target != top && !parents.iter_ancestors(target).any(|ancestor| ancestor == top) {
        debug!(?top, ?target, "popover focus left its surface");
        commands.trigger(RequestClose { source: top });
    }
}

fn close_popover(mut event: On<RequestClose>, panels: Query<(), With<DismissiblePopover>>, mut commands: Commands) {
    let owner = event.event_target();
    if !panels.contains(owner) {
        return;
    }
    event.propagate(false);
    commands.queue(move |world: &mut World| close_popover_world(world, owner));
}

fn close_popover_world(world: &mut World, owner: Entity) {
    if world.resource::<OpenOverlays>().top() != Some(owner) {
        return;
    }
    let Some(panel) = world.get::<DismissiblePopover>(owner).cloned() else {
        return;
    };
    let retained = world.get::<RetainedPopover>(owner).is_some();
    if let Some(hook) = world.get::<PopoverOnClose>(owner).copied() {
        (hook.0)(world, owner);
    }
    world.resource_scope(|world, mut overlays: Mut<OpenOverlays>| {
        overlays.remove(owner, &mut world.commands());
    });
    let focused = world.resource::<InputFocus>().get();
    let restore = focused.is_none_or(|focused| {
        std::iter::successors(Some(focused), |entity| {
            world.get::<ChildOf>(*entity).map(ChildOf::parent)
        })
        .any(|entity| entity == owner)
    });
    if restore {
        let return_is_shown = !retained
            || std::iter::successors(Some(panel.return_focus), |entity| {
                world.get::<ChildOf>(*entity).map(ChildOf::parent)
            })
            .all(|entity| {
                world
                    .get::<Node>(entity)
                    .is_none_or(|node| node.display != Display::None)
                    && world.get::<Visibility>(entity) != Some(&Visibility::Hidden)
            });
        if return_is_shown && world.get_entity(panel.return_focus).is_ok() {
            world
                .resource_mut::<InputFocus>()
                .set(panel.return_focus, FocusCause::Navigated);
        } else {
            world.resource_mut::<InputFocus>().clear();
        }
    }
    world.entity_mut(owner).remove::<PendingPopoverFocus>();
    if retained {
        world
            .entity_mut(owner)
            .insert((Visibility::Hidden, TabNavigationDisabled(true)));
        if let Some(mut node) = world.get_mut::<Node>(owner) {
            node.display = Display::None;
        }
    } else {
        let frame = world.resource::<bevy::diagnostic::FrameCount>().0;
        world.entity_mut(owner).insert((Visibility::Hidden, Closing(frame)));
    }
}

/// Caller supplies the host with ChildOf and the content with its own actions.
/// The returned entity is the barrier and close target; `ModalParts::dialog`
/// exposes the inner surface for size, skin and accessible-label patches.
/// The shared focus scope initializes native Tab navigation after the scene
/// mounts. Nested dialogs return focus to their opener in the parent dialog.
pub fn modal(id: String, opener: Entity, content: impl SceneList) -> impl Scene {
    modal_scene(id, opener, None, content)
}

fn modal_scene(id: String, opener: Entity, label: Option<String>, content: impl SceneList) -> impl Scene {
    let barrier_name = format!("{id}-barrier");
    let dialog_name = format!("{id}-dialog");
    let accessibility = modal_accessibility(label);
    bsn! {
        ModalFocusScope Node::default() ClassList::new("barrier") GlobalZIndex(200)
        Name::new(barrier_name) DismissibleModal {return_focus:opener}
        on(keep_modal_backdrop_focus)
        ModalParts { dialog: #Dialog }
        Children [
            #Dialog accessibility TabIndex(-1) Node::default()
            ClassList::new("dialog") Name::new(dialog_name)
            on(stop_body_press)
            Children [{content}]
        ]
    }
}

pub(crate) fn modal_accessibility(label: Option<String>) -> AccessibilityNode {
    let mut accessibility = accesskit::Node::new(accesskit::Role::Dialog);
    accessibility.set_modal();
    if let Some(label) = label {
        accessibility.set_label(label);
    }
    AccessibilityNode(accessibility)
}

/// The same inner accessibility and input surface for business-owned modals.
/// Install `ModalFocusScope` and `ModalParts` on their registered barrier.
pub fn modal_surface(label: String) -> impl Bundle {
    (modal_accessibility(Some(label)), TabIndex(-1), observe(stop_body_press))
}

fn keep_modal_backdrop_focus(mut event: On<AcquireFocus>) {
    if event.event_target() == event.original_event_target() {
        // The same backdrop press also requests close. Its focus request must
        // not reach the window and clear the focus restored to the opener.
        event.propagate(false);
    }
}

/// Structural dialog slots: fixed header/footer and a shrinking scroll body.
/// Place inside `modal`; patch its dialog's Node/classes for full-screen versus
/// bounded presentation. Content state and asynchronous close policy stay with
/// the caller. User-visible headings and close actions are supplied as slots.
/// The body uses existing `EnhancedScroll`; the host installs the existing
/// scroll plugin (already supplied by UiWidgetPlugin in the application).
pub fn dialog_shell(header: impl SceneList, body: impl SceneList, footer: impl SceneList) -> impl Scene {
    use crate::controls::dialog::{body_node, footer_node, header_node, shell_node};
    bsn! {
        template(|_| Ok(Node { flex_grow: 1.0, ..shell_node() }))
        ClassList::new("ly-dialog-shell")
        DialogShell { header:#Header, body: #Body, footer:#Footer }
        Children [
            #Header template(|_| Ok(header_node())) ClassList::new("ly-dialog-header") Children [{header}]
            --
            #Body template(|_| Ok(body_node()))
            crate::controls::EnhancedScroll
            ClassList::new("ly-dialog-body") Children [{body}]
            --
            #Footer template(|_| Ok(footer_node())) ClassList::new("ly-dialog-footer") Children [{footer}]
        ]
    }
}

/// A mounted dialog exposes its slots directly. It owns no application state
/// and does not decide which overlay should host or cover another dialog.
pub struct MountedDialog {
    pub root: Entity,
    pub panel: Entity,
    pub slots: DialogShell,
}

/// Mount a complete focus scope and its first page. Additional pages and
/// caller-owned overlays use the same shell without opening another scope.
pub fn mount_dialog(
    world: &mut World,
    name: &str,
    opener: Entity,
    label: String,
    header: impl SceneList,
) -> Option<MountedDialog> {
    let scene = modal_scene(name.into(), opener, Some(label), ());
    let root = match world.spawn_scene(scene) {
        Ok(root) => root.id(),
        Err(error) => {
            error!(?error, name, "could not mount dialog");
            return None;
        }
    };
    let panel = world
        .get::<ModalParts>(root)
        .expect("modal_scene binds its panel")
        .dialog;
    let Some((page, slots)) = spawn_dialog_page(world, header) else {
        world.despawn(root);
        return None;
    };
    world.entity_mut(page).insert(ChildOf(panel));
    Some(MountedDialog { root, panel, slots })
}

/// One page inside an existing dialog, including caller-owned pickers.
pub fn mount_dialog_page(world: &mut World) -> Option<(Entity, DialogShell)> {
    spawn_dialog_page(world, ())
}

fn spawn_dialog_page(world: &mut World, header: impl SceneList) -> Option<(Entity, DialogShell)> {
    match world.spawn_scene(dialog_shell(header, (), ())) {
        Ok(page) => {
            let slots = *page.get::<DialogShell>().expect("dialog_shell binds its three slots");
            Some((page.id(), slots))
        }
        Err(error) => {
            error!(?error, "could not mount dialog page");
            None
        }
    }
}

/// A close action for a dismissible modal. The nearest modal remains the
/// decision maker, including any caller-provided close guard.
pub fn modal_close_button(label: String, icon: bevy_resvg::prelude::UiSvg) -> impl Scene {
    bsn! {
        @super::icon_button(label, bsn_list! { @super::svg_icon(icon) ClassList::new("button-icon") }, super::ButtonKind::Ghost)
        on(|event: On<bevy::ui_widgets::Activate>, mut commands: Commands| {
            commands.trigger(RequestClose { source: event.entity });
        })
    }
}

/// Title and close action for a dialog which keeps its targeted close policy.
pub fn dialog_heading(title: String, close: String, icon: bevy_resvg::prelude::UiSvg) -> impl Bundle {
    children![
        (
            Text::new(title),
            ClassList::new("ly-dialog-title"),
            Node {
                flex_grow: 1.0,
                min_width: Val::ZERO,
                ..default()
            }
        ),
        dialog_close_button(close, icon)
    ]
}

/// Shared icon action for a business-owned dialog and its targeted close event.
pub fn dialog_close_button(label: String, icon: bevy_resvg::prelude::UiSvg) -> impl Bundle {
    let (button, hovered, tab, mut classes, accessible) = super::icon_button_root(label, super::ButtonKind::Ghost);
    classes.add("touch-target");
    (
        button,
        hovered,
        tab,
        classes,
        accessible,
        children![super::button_icon(icon)],
        observe(|event: On<bevy::ui_widgets::Activate>, mut commands: Commands| {
            commands.trigger(crate::RequestDialogClose { entity: event.entity });
        }),
    )
}

fn close_modal(
    mut event: On<RequestClose>,
    owners: Query<&DismissibleModal>,
    entities: Query<Entity>,
    frame: Res<bevy::diagnostic::FrameCount>,
    mut overlays: ResMut<OpenOverlays>,
    mut focus: ResMut<InputFocus>,
    mut commands: Commands,
) {
    let entity = event.event_target();
    let Ok(owner) = owners.get(entity) else { return };
    event.propagate(false);
    if overlays.top() != Some(entity) {
        return;
    }
    overlays.remove(entity, &mut commands);
    if entities.contains(owner.return_focus) {
        focus.set(owner.return_focus, FocusCause::Navigated);
    } else {
        focus.clear();
    }
    commands.entity(entity).insert((Visibility::Hidden, Closing(frame.0)));
}
fn finish_close(frame: Res<bevy::diagnostic::FrameCount>, closing: Query<(Entity, &Closing)>, mut commands: Commands) {
    for (entity, at) in &closing {
        if frame.0 != at.0 {
            commands.entity(entity).despawn();
        }
    }
}
