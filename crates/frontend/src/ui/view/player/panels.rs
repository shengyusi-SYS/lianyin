//! Appearance controls shared by the fullscreen player and ordinary bars.
mod fields;
use crate::ui::layout::ShellGlassPane;
pub(crate) use fields::{Field, ParameterGroup};
use fields::{GlassField, ValueLabel};

use super::{
    chrome::{Action, PanelRequested},
    layout::PlayerLayout,
    preferences::{self, Preferences},
    *,
};
use bevy::{
    ecs::template::template,
    input_focus::InputFocusVisible,
    ui::{Checked, InteractionDisabled},
    ui_widgets::{RequestClose, SliderDragState, ValueChange, popover::PopoverAlign},
};
use bevy_flair::prelude::*;
use lianyin_share::structs::settings::{
    GlassOptics, PlayerGlassSettings, PlayerLightMode, PlayerPreferences, PlayerToolbarStyle, ShellGlassSettings,
};
use ui_widget::{
    TapActivate,
    design_system::{self as ds, ButtonKind, SliderOptions},
};

#[cfg(test)]
#[path = "native_slider_tests.rs"]
mod native_slider_tests;

pub(crate) fn install(app: &mut App) {
    super::panel_host::install(app);
    super::queue_panel::install(app);
    super::zone_panel::install(app);
    super::volume_panel::install(app);
    app.add_observer(open_requested)
        .add_observer(close_button)
        .add_observer(choose)
        .add_observer(toggle)
        .add_observer(adjust)
        .add_observer(reset)
        .add_observer(disclosure_changed)
        .add_observer(fields::disclosure_changed)
        .add_observer(fields::cancel_preview)
        .add_systems(Update, sync);
}

#[derive(Component)]
struct PanelRoot;

/// Positioning stays at the 100% header location while the scene zooms.
/// The actual button remains the popover's return-focus target.
#[derive(Component, Default, Clone)]
pub(super) struct AppearanceAnchor;
#[derive(Component, Default, Clone)]
struct Close;

#[derive(Clone, Copy)]
pub(crate) enum GlassTarget {
    Fullscreen,
    Shell(ShellGlassPane),
}

impl GlassTarget {
    fn optics(self, prefs: &Preferences) -> GlassOptics {
        match self {
            Self::Fullscreen => prefs.value.glass.optics,
            Self::Shell(ShellGlassPane::Playback) => prefs.shell_glass.playback,
            Self::Shell(ShellGlassPane::Navigation) => prefs.shell_glass.navigation,
        }
    }

    fn optics_mut(self, prefs: &mut Preferences) -> &mut GlassOptics {
        match self {
            Self::Fullscreen => &mut prefs.value.glass.optics,
            Self::Shell(ShellGlassPane::Playback) => &mut prefs.shell_glass.playback,
            Self::Shell(ShellGlassPane::Navigation) => &mut prefs.shell_glass.navigation,
        }
    }

    fn reset(self, prefs: &mut Preferences) {
        match self {
            Self::Fullscreen => prefs.value.glass = PlayerGlassSettings::default(),
            Self::Shell(pane) => {
                let defaults = ShellGlassSettings::default();
                match pane {
                    ShellGlassPane::Playback => prefs.shell_glass.playback = defaults.playback,
                    ShellGlassPane::Navigation => prefs.shell_glass.navigation = defaults.navigation,
                }
                prefs.shell_glass.blur = defaults.blur;
            }
        }
    }

    fn disabled(self, prefs: PlayerPreferences) -> bool {
        matches!(self, Self::Fullscreen) && prefs.toolbar == PlayerToolbarStyle::Simple
    }
}

#[derive(Component, Clone, Copy)]
enum Reset {
    Glass(GlassTarget),
    PageScale(PlayerLayout),
}
impl Default for Reset {
    fn default() -> Self {
        Self::Glass(GlassTarget::Fullscreen)
    }
}

#[derive(Component, Clone, Copy)]
enum Section {
    Effects,
    Glass(GlassTarget),
}
impl Default for Section {
    fn default() -> Self {
        Self::Glass(GlassTarget::Fullscreen)
    }
}
impl Section {
    fn slug(self) -> &'static str {
        match self {
            Self::Effects => "player-effects",
            Self::Glass(GlassTarget::Fullscreen) => "player-glass",
            Self::Glass(GlassTarget::Shell(ShellGlassPane::Playback)) => "shell-playback-glass",
            Self::Glass(GlassTarget::Shell(ShellGlassPane::Navigation)) => "shell-navigation-glass",
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::Effects => "player-effects",
            Self::Glass(GlassTarget::Fullscreen) => "player-glass-parameters",
            Self::Glass(GlassTarget::Shell(ShellGlassPane::Playback)) => "settings-glass-playback",
            Self::Glass(GlassTarget::Shell(ShellGlassPane::Navigation)) => "settings-glass-navigation",
        }
    }
}
#[derive(Component, Default, Clone)]
struct SectionControls;
#[derive(Component, Clone, Copy, PartialEq)]
enum Choice {
    Light(PlayerLightMode),
    Toolbar(PlayerToolbarStyle),
}
impl Default for Choice {
    fn default() -> Self {
        Self::Light(PlayerLightMode::Auto)
    }
}
#[derive(Component, Default, Clone, Copy)]
enum Toggle {
    #[default]
    Dynamic,
    Adaptive,
    WordLyrics,
}
fn open_requested(event: On<PanelRequested>, focus: Res<InputFocusVisible>, mut commands: Commands) {
    if event.action != Action::Appearance {
        return;
    }
    let request = *event.event();
    let keyboard = focus.0;
    commands.queue(move |world: &mut World| open(world, request, keyboard));
}
fn open(world: &mut World, request: PanelRequested, keyboard: bool) {
    if let Some(top) = world.resource::<ds::OpenOverlays>().top() {
        let same = world.get::<PanelRoot>(top).is_some();
        world.trigger(RequestClose { source: top });
        if same {
            return;
        }
    }
    let Ok(anchor) = world.query_filtered::<Entity, With<AppearanceAnchor>>().single(world) else {
        error!("player appearance positioning anchor is missing");
        return;
    };
    let i18n = world.resource::<I18n>().clone();
    let icons = world.resource::<ResSvgIcons>().icons.clone();
    let title = i18n.t("player-appearance");
    let content = bsn_list! {
            @heading(title.clone(),&icons,&i18n)
            -- Node::default() ClassList::new("player-panel-scroll") ui_widget::EnhancedScroll
            Children [
                Node::default() ClassList::new("player-field-group") Children [
                    Text({i18n.t("player-light-mode")}) ClassList::new("player-field-label")
                    -- @ds::segmented(i18n.t("player-light-mode"),bsn_list! {
                        @choice("player-light-auto",Choice::Light(PlayerLightMode::Auto),&i18n)
                        -- @choice("player-light-light",Choice::Light(PlayerLightMode::Light),&i18n)
                        -- @choice("player-light-dark",Choice::Light(PlayerLightMode::Dark),&i18n)
                    })
                ]
                -- Node::default() ClassList::new("player-field-group") Children [
                    Text({i18n.t("player-toolbar")}) ClassList::new("player-field-label")
                    -- @ds::segmented(i18n.t("player-toolbar"),bsn_list! {
                        @choice("player-toolbar-glass",Choice::Toolbar(PlayerToolbarStyle::Glass),&i18n)
                        -- @choice("player-toolbar-simple",Choice::Toolbar(PlayerToolbarStyle::Simple),&i18n)
                    })
                ]
                -- @disclosure(Section::Effects,&icons,&i18n)
                -- @disclosure(Section::Glass(GlassTarget::Fullscreen),&icons,&i18n)
            ]
    };
    let placement = ds::AnchoredPlacement {
        align: PopoverAlign::End,
        gap: 8.0,
        margin: 12.0,
        ..default()
    };
    match world.spawn_scene(ds::popover(title, request.opener, placement, keyboard, content)) {
        Ok(mut entity) => {
            entity.insert((
                ChildOf(anchor),
                PanelRoot,
                ParameterGroup::default(),
                ds::PopoverOnClose(fields::close_panel),
                Name::new("player-appearance-panel"),
            ));
        }
        Err(error) => error!(?error, "could not build player control panel"),
    }
}

pub(crate) fn mount_shell_glass(
    mount: &mut EntityWorldMut,
    pane: ShellGlassPane,
    icons: &crate::plugin::svg_icon::SvgIconsArc,
    i18n: &I18n,
) {
    mount.insert(ClassList::new("ly-shell-glass"));
    if let Err(error) = mount.apply_scene(bsn! {
        Children [@disclosure(Section::Glass(GlassTarget::Shell(pane)), icons, i18n)]
    }) {
        error!(?error, "could not build shell glass controls");
    }
}

fn disclosure(section: Section, icons: &crate::plugin::svg_icon::SvgIconsArc, i18n: &I18n) -> impl Scene {
    let label = i18n.t(section.label());
    let name = Name::new(format!("{}-disclosure", section.slug()));
    let toggle = Name::new(format!("{}-disclosure-toggle", section.slug()));
    bsn! {
        section Node::default() ClassList::new("player-field-group") name
        template(|_| Ok(ui_widget::CollapsiblePanel { expanded:false }))
        Children [
            @disclosure_header(label, icons, toggle, bsn_list! {})
            -- SectionControls Node::default() ClassList::new("player-field-group")
            template(|_| Ok(ui_widget::CollapsibleContent))
        ]
    }
}

fn disclosure_header(
    label: String,
    icons: &crate::plugin::svg_icon::SvgIconsArc,
    name: Name,
    detail: impl SceneList,
) -> impl Scene {
    bsn! {
        @ds::button_with_content(bsn_list! {
            @ds::svg_icon(icons.chevron_down())
            template(|_| Ok(ui_widget::CollapsibleChevron))
            ClassList::new("player-disclosure-chevron") Pickable::IGNORE
            -- Text(label) ClassList::new("player-field-label") Pickable::IGNORE
            -- {detail}
        },ButtonKind::Ghost)
        template(|_| Ok(ui_widget::CollapsibleHeader))
        ClassList::new("button ghost player-disclosure-toggle") name
    }
}

fn disclosure_changed(
    event: On<ui_widget::CollapsibleChanged>,
    sections: Query<(&Section, &Children)>,
    slots: Query<(), With<SectionControls>>,
    headers: Query<(), With<ui_widget::CollapsibleHeader>>,
    mut commands: Commands,
) {
    let Ok((&section, children)) = sections.get(event.entity) else {
        return;
    };
    let Some(body) = children.iter().find(|child| slots.contains(*child)) else {
        return;
    };
    let Some(header) = children.iter().find(|child| headers.contains(*child)) else {
        return;
    };
    let expanded = event.expanded;
    commands.queue(move |world: &mut World| {
        if !expanded {
            fields::close_section(world, body, header);
            if let Ok(mut body) = world.get_entity_mut(body) {
                body.despawn_children();
            }
            return;
        }
        if world.get_entity(body).is_err() {
            return;
        }
        let p = world.resource::<Preferences>().clone();
        let i18n = world.resource::<I18n>().clone();
        let icons = world.resource::<ResSvgIcons>().icons.clone();
        let result = match section {
            Section::Effects => {
                let controls = bsn! {
                    Children [
                        @toggle_row("player-effects-dynamic",Toggle::Dynamic,&i18n)
                        -- @toggle_row("player-effects-adaptive",Toggle::Adaptive,&i18n)
                        -- Text({i18n.t("player-effects-adaptive-hint")}) ClassList::new("player-field-description")
                        -- @fields::row(Field::Fps,&p,&icons,&i18n)
                        -- @fields::row(Field::Scale,&p,&icons,&i18n)
                        -- @fields::row(Field::PageScale(PlayerLayout::Portrait),&p,&icons,&i18n)
                        -- @fields::row(Field::PageScale(PlayerLayout::Landscape),&p,&icons,&i18n)
                    ]
                };
                world.entity_mut(body).apply_scene(controls)
            }
            Section::Glass(target) => {
                let blur = match target {
                    GlassTarget::Fullscreen => Field::Blur,
                    GlassTarget::Shell(_) => Field::ShellBlur,
                };
                let rows = GlassField::ALL
                    .into_iter()
                    .map(|field| Field::Glass(target, field))
                    .chain(std::iter::once(blur))
                    .map(|field| fields::row(field, &p, &icons, &i18n))
                    .collect::<Vec<_>>();
                let name = Name::new(format!("{}-reset", section.slug()));
                world.entity_mut(body).apply_scene(bsn! {
                    Children [
                        @ds::button(i18n.t("player-glass-reset"),ButtonKind::Ghost)
                        Reset::Glass(target) name
                        -- {rows}
                    ]
                })
            }
        };
        if let Err(error) = result {
            error!(?error, "could not build appearance controls");
        }
    });
}

fn heading(title: String, icons: &crate::plugin::svg_icon::SvgIconsArc, i18n: &I18n) -> impl Scene {
    bsn! {
        Node::default() ClassList::new("player-panel-header") Children [
            Text(title) ClassList::new("player-panel-title")
            -- @ds::icon_button(i18n.t("close"),bsn_list!{@chrome::icon(icons.x())},ButtonKind::Ghost)
            Close Name::new("player-panel-close")
        ]
    }
}
fn choice(key: &str, selection: Choice, i18n: &I18n) -> impl Scene {
    let label = i18n.t(key);
    let name = Name::new(key.to_owned());
    bsn! { @ds::segmented_item(label.clone(),bsn_list! {Text(label) ClassList::new("player-field-label") Pickable::IGNORE}) selection name }
}
pub(crate) fn word_lyrics_toggle() -> impl Component {
    Toggle::WordLyrics
}

fn toggle_row(key: &str, toggle: Toggle, i18n: &I18n) -> impl Scene {
    let label = i18n.t(key);
    let name = Name::new(key.to_owned());
    bsn! {
        Node::default() ClassList::new("player-field-row") Children [
            Text({label.clone()}) ClassList::new("player-field-label")
            -- @ds::switch(label) toggle name
        ]
    }
}
fn close_button(
    event: On<TapActivate>,
    buttons: Query<(), With<Close>>,
    parents: Query<&ChildOf>,
    panels: Query<(), With<PanelRoot>>,
    mut commands: Commands,
) {
    if !buttons.contains(event.entity) {
        return;
    }
    if let Some(source) = parents.iter_ancestors(event.entity).find(|e| panels.contains(*e)) {
        commands.trigger(RequestClose { source });
    }
}
fn change(world: &mut World, edit: impl FnOnce(&mut Preferences), commit: bool) {
    let mut state = world.resource_mut::<Preferences>();
    edit(&mut state);
    state.value = state.value.normalized();
    state.shell_glass = state.shell_glass.normalized();
    if commit {
        preferences::save(world);
    }
}
fn choose(event: On<ValueChange<Entity>>, choices: Query<&Choice>, mut commands: Commands) {
    let Ok(&choice) = choices.get(event.value) else {
        return;
    };
    commands.queue(move |world: &mut World| {
        change(
            world,
            |p| match choice {
                Choice::Light(v) => p.value.light_mode = v,
                Choice::Toolbar(v) => p.value.toolbar = v,
            },
            true,
        )
    });
}
fn toggle(event: On<ValueChange<bool>>, toggles: Query<&Toggle>, mut commands: Commands) {
    let Ok(&toggle) = toggles.get(event.source) else {
        return;
    };
    let value = event.value;
    commands.queue(move |world: &mut World| {
        change(
            world,
            |p| match toggle {
                Toggle::Dynamic => p.value.effects.dynamic = value,
                Toggle::Adaptive => p.value.effects.adaptive = value,
                Toggle::WordLyrics => p.value.word_lyrics = value,
            },
            true,
        )
    });
}
fn adjust(
    event: On<ValueChange<f32>>,
    mut fields: Query<(&Field, &mut fields::Preview)>,
    state: Res<Preferences>,
    mut commands: Commands,
) {
    let Ok((&field, mut preview)) = fields.get_mut(event.source) else {
        return;
    };
    if field.disabled(state.value) {
        return;
    }
    let (value, commit) = (event.value, event.is_final);
    if commit {
        preview.0 = None;
    } else if preview.0.is_none() {
        preview.0 = Some(field.value(&state));
    }
    commands.queue(move |world: &mut World| change(world, |p| field.set(p, value), commit));
}
fn reset(event: On<TapActivate>, buttons: Query<&Reset>, mut commands: Commands) {
    if let Ok(&reset) = buttons.get(event.entity) {
        commands.queue(move |world: &mut World| {
            change(
                world,
                |p| match reset {
                    Reset::Glass(target) => target.reset(p),
                    Reset::PageScale(layout) => layout.set_scale_percent(&mut p.value, 100),
                },
                true,
            )
        });
    }
}

fn sync(
    mut commands: Commands,
    state: Res<Preferences>,
    i18n: Res<I18n>,
    choices: Query<(Entity, &Choice, Has<Checked>)>,
    toggles: Query<(Entity, &Toggle, Has<Checked>)>,
    fields: Query<(Entity, &Field, &SliderValue, &SliderDragState, Has<InteractionDisabled>)>,
    resets: Query<(Entity, &Reset, Has<InteractionDisabled>)>,
    mut labels: Query<(&ValueLabel, &mut Text)>,
) {
    let p = state.value;
    for (entity, choice, checked) in &choices {
        let next = match choice {
            Choice::Light(v) => *v == p.light_mode,
            Choice::Toolbar(v) => *v == p.toolbar,
        };
        if checked != next {
            if next {
                commands.entity(entity).insert(Checked);
            } else {
                commands.entity(entity).remove::<Checked>();
            }
        }
    }
    for (entity, toggle, checked) in &toggles {
        let next = match toggle {
            Toggle::Dynamic => p.effects.dynamic,
            Toggle::Adaptive => p.effects.adaptive,
            Toggle::WordLyrics => p.word_lyrics,
        };
        if checked != next {
            if next {
                commands.entity(entity).insert(Checked);
            } else {
                commands.entity(entity).remove::<Checked>();
            }
        }
    }
    for (entity, field, value, drag, disabled) in &fields {
        let next = field.value(&state);
        if (!drag.dragging || matches!(field, Field::PageScale(_))) && value.0 != next {
            commands.entity(entity).insert(SliderValue(next));
        }
        let next = field.disabled(p);
        if next != disabled {
            if next {
                commands.entity(entity).insert(InteractionDisabled);
            } else {
                commands.entity(entity).remove::<InteractionDisabled>();
            }
        }
    }
    for (entity, reset, disabled) in &resets {
        let next = matches!(reset, Reset::Glass(target) if target.disabled(p));
        if next != disabled {
            if next {
                commands.entity(entity).insert(InteractionDisabled);
            } else {
                commands.entity(entity).remove::<InteractionDisabled>();
            }
        }
    }
    for (field, mut text) in &mut labels {
        let next = field.0.format(&state, &i18n);
        if text.0 != next {
            text.0 = next;
        }
    }
}
