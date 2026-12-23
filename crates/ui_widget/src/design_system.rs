//! Opt-in components for the shared design package. No business or glass dependency.
//! Install this plugin once; it owns Flair for these components, not the legacy Theme* markers.
use bevy::ecs::template::template;
use bevy::{
    a11y::AccessibilityNode,
    color::Alpha,
    input_focus::tab_navigation::{TabIndex, TabNavigationPlugin},
    picking::hover::Hovered,
    prelude::*,
    text::TextCursorStyle,
    ui_widgets::{Button, SliderRange, SliderThumb, TrackClick},
};
use bevy_flair::prelude::*;

mod anchored_placement;
mod choice;
mod overlay;
mod selection;
pub use crate::controls::slider::{SliderFill, SliderInteractionEnd, SliderPixelSnap, cancel_slider_interaction};
use crate::controls::slider::{SliderPresentation, install_presentation, slider_root};
pub use anchored_placement::{AnchoredPlacement, OverlayViewportInsets, translate_ui_subtree};
pub use bevy::ui_widgets::RequestClose;
pub use choice::{
    ChoiceItem, choice_button, choice_copy, choice_group, choice_icon, choice_navigation, choice_search_keys,
};
pub(crate) use overlay::modal_accessibility;
pub use overlay::{
    DialogShell, DismissibleModal, DismissiblePopover, ForeignOverlay, ModalFocusScope, ModalInitialFocus, ModalParts,
    OpenOverlays, OverlayPlugin, PopoverOnClose, PopoverParts, Popup, RetainedPopover, action_menu,
    compact_action_menu, dialog_close_button, dialog_heading, dialog_shell, labelled_menu_item, menu_item,
    menu_panel_root, modal, modal_surface, popover, popup, popup_panel, popup_panel_base, reopen_popover,
    request_top_overlay_close,
};
pub use selection::{segmented, segmented_item, switch, switch_control, tab, tabs};

pub struct DesignSystemPlugin;
impl Plugin for DesignSystemPlugin {
    fn build(&self, app: &mut App) {
        app.add_plugins(OverlayPlugin);
        install_presentation(app);
        app.add_plugins(FlairPlugin)
            .add_systems(Update, surface_class)
            .add_systems(
                PostUpdate,
                input_cursor
                    .after(bevy_flair::style::StyleSystems::ApplyComputedProperties)
                    .before(bevy::ui::UiSystems::Layout),
            );
        if !app.is_plugin_added::<TabNavigationPlugin>() {
            app.add_plugins(TabNavigationPlugin);
        }
    }
}

#[derive(Component, Default, Clone)]
#[require(SliderPresentation)]
pub struct DesignSlider;
#[derive(Component, Default, Clone)]
pub(crate) struct DesignTextInput;

/// Shared buttons are styled UI nodes, including when mounted by an async result.
#[derive(Component, Default, Clone, Copy)]
#[require(Node, Button)]
pub struct DesignButton;

#[derive(Clone, Copy)]
pub enum ButtonKind {
    Primary,
    Secondary,
    Ghost,
    Destructive,
}

#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
pub enum SurfaceKind {
    #[default]
    Plain,
    Glass,
}

#[derive(Component, Default, Clone, Copy)]
pub struct DesignSurface(pub SurfaceKind);

#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
pub enum TransportKind {
    Previous,
    #[default]
    Toggle,
    Next,
}

#[derive(Component, Default, Clone, Copy)]
pub struct TransportAction(pub TransportKind);

pub fn label(value: String, muted: bool) -> impl Scene {
    let class = if muted { "ly-muted" } else { "ly-label" };
    bsn! { Text(value) ClassList::new(class) Pickable::IGNORE }
}

/// One registered SVG asset as a scene root. Native Node/classes remain
/// patchable; physical raster sizing and hot text-color tinting are shared.
pub fn svg_icon(icon: bevy_resvg::prelude::UiSvg) -> impl Scene {
    bsn! {
        template(move |_| Ok(icon.clone()))
        TextColor::default()
        Node { width: px(20), height: px(20) }
        Pickable::IGNORE
    }
}

fn button_classes(kind: ButtonKind) -> &'static str {
    match kind {
        ButtonKind::Primary => "button",
        ButtonKind::Secondary => "button soft",
        ButtonKind::Ghost => "button ghost",
        ButtonKind::Destructive => "button ghost button-danger",
    }
}

/// Shared root for ECS callers that attach native actions and runtime markers.
pub fn button_root(kind: ButtonKind) -> (DesignButton, Hovered, TabIndex, ClassList) {
    (
        DesignButton,
        Hovered::default(),
        TabIndex(0),
        ClassList::new(button_classes(kind)),
    )
}

pub fn button_label(caption: String) -> (Text, ClassList, Pickable) {
    (Text(caption), ClassList::new("button-label"), Pickable::IGNORE)
}

pub fn button_icon(icon: bevy_resvg::prelude::UiSvg) -> impl Bundle {
    (
        icon,
        Node::default(),
        TextColor::default(),
        ClassList::new("button-icon"),
        Pickable::IGNORE,
    )
}

pub fn icon_button_root(
    label: String,
    kind: ButtonKind,
) -> (DesignButton, Hovered, TabIndex, ClassList, AccessibilityNode) {
    let (button, hovered, tab, mut classes) = button_root(kind);
    classes.add("icon-button");
    (button, hovered, tab, classes, button_accessibility(label))
}

fn button_accessibility(label: String) -> AccessibilityNode {
    let mut accessibility = accesskit::Node::new(accesskit::Role::Button);
    accessibility.set_label(label);
    AccessibilityNode(accessibility)
}

/// Labelled button for ECS callers. Scene callers share the same native root.
pub fn labelled_button(caption: String, kind: ButtonKind, icon: Option<bevy_resvg::prelude::UiSvg>) -> impl Bundle {
    labelled_button_bundle(caption, kind, icon, false)
}

/// A labelled control with a 44px touch target, including on dense surfaces.
pub fn touch_button(caption: String, kind: ButtonKind, icon: Option<bevy_resvg::prelude::UiSvg>) -> impl Bundle {
    labelled_button_bundle(caption, kind, icon, true)
}

/// A content-sized button for names that may need to wrap within the available width.
/// Keep this opt-in: ordinary action captions and fixed-height rows use the standard label.
pub fn wrapping_button(
    caption: String,
    kind: ButtonKind,
    trailing_icon: bevy_resvg::prelude::UiSvg,
    class: &'static str,
) -> impl Bundle {
    let (button, hovered, tab, mut classes) = button_root(kind);
    classes.add(class);
    let accessibility = button_accessibility(caption.clone());
    (
        (button, hovered, tab, classes),
        accessibility,
        Node {
            max_width: Val::Percent(100.0),
            justify_content: JustifyContent::FlexStart,
            ..default()
        },
        children![wrapping_label(caption, "button-label"), button_icon(trailing_icon),],
    )
}

/// A name inside a wrapping row needs both its preferred width and the
/// ability to break a single long token when the row really is narrow.
pub fn wrapping_label(caption: String, class: &'static str) -> impl Bundle {
    let label_cell = Node {
        min_width: Val::ZERO,
        grid_column: GridPlacement::start(1),
        grid_row: GridPlacement::start(1),
        ..default()
    };
    (
        Node {
            display: Display::Grid,
            grid_template_columns: vec![GridTrack::minmax(
                MinTrackSizingFunction::Px(0.0),
                MaxTrackSizingFunction::Fraction(1.0),
            )],
            min_width: Val::ZERO,
            max_width: Val::Percent(100.0),
            ..default()
        },
        Pickable::IGNORE,
        children![
            // The hidden label gives flex layout the preferred width. The visible label
            // wraps and measures height in the same cell once that width is constrained.
            (
                Text::new(caption.clone()),
                ClassList::new(class),
                Pickable::IGNORE,
                TextLayout::no_wrap(),
                label_cell.clone(),
                Visibility::Hidden,
            ),
            (
                Text::new(caption),
                ClassList::new(class),
                Pickable::IGNORE,
                TextLayout::linebreak(bevy::text::LineBreak::WordOrCharacter),
                label_cell,
            ),
        ],
    )
}

/// Keep preferred-width measurement and the visible text in sync.
pub fn set_wrapping_label(world: &mut World, cell: Entity, caption: &str) {
    let Some([measure, label]) = world
        .get::<Children>(cell)
        .and_then(|children| <[Entity; 2]>::try_from(&**children).ok())
    else {
        return;
    };
    if world.get::<Text>(label).is_some_and(|text| text.0 == caption) {
        return;
    }
    if let Some(mut text) = world.get_mut::<Text>(measure) {
        text.0.clear();
        text.0.push_str(caption);
    }
    if let Some(mut text) = world.get_mut::<Text>(label) {
        text.0.clear();
        text.0.push_str(caption);
    }
}

/// Update a mounted wrapping button's text and accessible name in place.
pub fn set_wrapping_button_caption(world: &mut World, button: Entity, caption: String) {
    let Some(&cell) = world.get::<Children>(button).and_then(|children| children.first()) else {
        return;
    };
    set_wrapping_label(world, cell, &caption);
    if let Some(mut accessibility) = world.get_mut::<AccessibilityNode>(button) {
        accessibility.set_label(caption);
    }
}

fn labelled_button_bundle(
    caption: String,
    kind: ButtonKind,
    icon: Option<bevy_resvg::prelude::UiSvg>,
    touch_target: bool,
) -> impl Bundle {
    let (button, hovered, tab, mut classes) = button_root(kind);
    if touch_target {
        classes.add("touch-target");
    }
    (
        (button, hovered, tab, classes),
        Node::default(),
        Children::spawn(SpawnWith(move |parent: &mut ChildSpawner| {
            if let Some(icon) = icon {
                parent.spawn(button_icon(icon));
            }
            parent.spawn(button_label(caption));
        })),
    )
}

/// Use the application editor and its field options with an inset search icon.
pub fn search_field(props: crate::TextInputProps, icon: bevy_resvg::prelude::UiSvg) -> impl Bundle {
    crate::controls::text_input::search_field(props, icon)
}
pub fn button(caption: String, kind: ButtonKind) -> impl Scene {
    button_with_content(
        bsn_list! {Text(caption) ClassList::new("button-label") Pickable::IGNORE},
        kind,
    )
}
/// A standard text-bearing button with consumer-owned content. Icon-only
/// actions use `icon_button` to supply an explicit accessible label.
pub fn button_with_content(content: impl SceneList, kind: ButtonKind) -> impl Scene {
    let (button, hovered, tabindex, classes) = button_root(kind);
    bsn! {
        button hovered Node::default() tabindex classes
        Children [{content}]
    }
}
/// Caller supplies a registered SVG/image scene. The accessible label is required.
pub fn icon_button(label: String, icon: impl SceneList, kind: ButtonKind) -> impl Scene {
    let (button, hovered, tabindex, mut classes) = button_root(kind);
    classes.add("icon-button");
    let accessibility = button_accessibility(label);
    bsn! {
        button hovered Node::default() tabindex classes accessibility
        Children [{icon}]
    }
}
/// A single-line search with consumer-supplied value and character policy.
pub fn search_input(label: String, props: crate::TextInputProps) -> impl Scene {
    crate::controls::text_input::search_input(label, props)
}
fn input_cursor(
    mut inputs: Query<
        (&TextColor, &mut TextCursorStyle),
        (With<DesignTextInput>, Or<(Changed<TextColor>, Added<TextCursorStyle>)>),
    >,
) {
    for (text, mut cursor) in &mut inputs {
        let desired = TextCursorStyle {
            color: text.0,
            selection_color: text.0.with_alpha(0.28),
            unfocused_selection_color: text.0.with_alpha(0.14),
            ..*cursor
        };
        if *cursor != desired {
            *cursor = desired;
        }
    }
}
/// Subpixel layout keeps a moving thumb's physical diameter stable at fractional sizes.
pub fn slider(value: f32, start: f32, end: f32) -> impl Scene {
    let (slider, value, range, layout, tab, hover) = slider_root(value, SliderRange::new(start, end), TrackClick::Snap);
    bsn! {
        DesignSlider slider value range hover tab layout Node::default()
        ClassList::new("ly-slider")
        Children [
            Node::default() ClassList::new("ly-slider-track") Pickable::IGNORE
            Children [SliderFill Node::default() ClassList::new("slider-fill") Pickable::IGNORE]
            --
            SliderThumb Node::default() ClassList::new("ly-slider-thumb") Pickable::IGNORE
        ]
    }
}

/// Creation-time slider configuration. Runtime value, range, step, precision and
/// disabled state remain native components, so callers can update them in place.
#[derive(Clone, Debug)]
pub struct SliderOptions {
    pub label: String,
    pub step: f32,
    pub precision: i32,
}

/// A labelled slider with a keyboard step, decimal precision and a 44px hit area.
/// Patch `InteractionDisabled` to disable it. Observe native `ValueChange<f32>`;
/// its `is_final` distinguishes drag previews from release/keyboard commits.
/// `SliderValue` updates locally; business commands and acknowledgements belong
/// to the consumer. The `ly-slider-control` skin centers its track and thumb.
pub fn slider_with_options(value: f32, start: f32, end: f32, options: SliderOptions) -> impl Scene {
    use bevy::ui_widgets::{SliderPrecision, SliderStep};

    let mut accessibility = accesskit::Node::new(accesskit::Role::Slider);
    accessibility.set_label(options.label);
    let step = options.step;
    let precision = options.precision;
    bsn! {
        @slider(value, start, end)
        SliderStep(step) SliderPrecision(precision)
        AccessibilityNode(accessibility)
        Node { min_height: px(44) }
        ClassList::new("ly-slider ly-slider-control")
    }
}

pub fn panel(content: impl SceneList, kind: SurfaceKind) -> impl Scene {
    let class = if kind == SurfaceKind::Glass {
        "ly-panel ly-glass"
    } else {
        "ly-panel"
    };
    bsn! {
        Node::default()
        DesignSurface(kind)
        ClassList::new(class)
        Children [ {content} ]
    }
}

pub fn transport(captions: [String; 3]) -> impl Scene {
    let [previous, toggle, next] = captions;
    bsn! {
        Node::default() ClassList::new("ly-transport")
        Children [
            @button(previous, ButtonKind::Secondary) TransportAction(TransportKind::Previous)
            --
            @button(toggle, ButtonKind::Primary) TransportAction(TransportKind::Toggle)
            --
            @button(next, ButtonKind::Secondary) TransportAction(TransportKind::Next)
        ]
    }
}

fn surface_class(mut surfaces: Query<(&DesignSurface, &mut ClassList), Changed<DesignSurface>>) {
    for (surface, mut classes) in &mut surfaces {
        let glass = surface.0 == SurfaceKind::Glass;
        if glass != classes.contains("ly-glass") {
            if glass {
                classes.add("ly-glass");
            } else {
                classes.remove("ly-glass");
            }
        }
    }
}
