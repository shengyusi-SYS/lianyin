//! 自适应字体选择弹窗的局部预览、确认与会话合同。

use bevy::{
    ecs::world::CommandQueue,
    prelude::*,
    text::FontSource,
    ui::{FlexDirection, Overflow},
    ui_widgets::{Activate, observe},
};
use lianyin_share::structs::{
    invoke::{InvokeSenderTrait, SetFontSelectionInvoke},
    settings::{FontSelection, LyricFont},
};
use tracing::warn;
use ui_widget::{OverscrollBehavior, TapActivate, ThemeBackgroundColor, ThemeBorderColor, ThemeTextColor, tokens};

use crate::{
    i18n::I18n,
    plugin::{
        AsyncTask,
        font_manager::{
            ActiveUiFont, FontDialogPreviewResolved, FontPreviewText, FontRegistry, ReleaseFontDialogPreview,
            ResolveFontDialogPreview, SwitchFontEvent,
        },
        svg_icon::ResSvgIcons,
    },
    ui::ui_event::WarningEvent,
};

use super::{settings_row_copy, settings_row_description, settings_row_title, settings_row_with_copy};
#[cfg(test)]
use crate::router_setup::PageArgs;
use crate::ui::view::player::{
    effective_lyric_font, lyric_font_source,
    preferences::{self, Preferences},
};

#[derive(Component, Clone, Copy)]
pub(super) enum FontTarget {
    Interface,
    Lyrics,
}

impl FontTarget {
    fn dialog_title(self) -> &'static str {
        match self {
            Self::Interface => "settings-general-font-dialog-title",
            Self::Lyrics => "settings-appearance-lyric-font-title",
        }
    }
}

pub(super) fn font_row(i18n: &I18n, target: FontTarget) -> impl Bundle {
    let mut button = accesskit::Node::new(accesskit::Role::Button);
    button.set_label(i18n.t(target.dialog_title()));
    let title = match target {
        FontTarget::Interface => "settings-general-font",
        FontTarget::Lyrics => "settings-appearance-lyric-font",
    };
    settings_row_with_copy(
        settings_row_copy(
            settings_row_title(i18n.t(title)),
            (target, settings_row_description(i18n.t("settings-general-font-auto"))),
        ),
        (
            ui_widget::design_system::labelled_button(
                i18n.t("settings-general-font-edit"),
                ui_widget::design_system::ButtonKind::Secondary,
                None,
            ),
            bevy::a11y::AccessibilityNode(button),
            observe(move |_: On<TapActivate>, mut commands: Commands| {
                commands.trigger(OpenFontDialog(target));
            }),
        ),
        false,
    )
}

fn lyric_label(choice: &LyricFont, i18n: &I18n) -> String {
    match choice {
        LyricFont::Auto => i18n.t("settings-general-font-auto"),
        LyricFont::Interface => i18n.t("settings-appearance-follow-interface"),
        LyricFont::Family(name) => name.clone(),
    }
}

pub(super) fn sync_font_labels(
    active: Res<ActiveUiFont>,
    preferences: Res<Preferences>,
    registry: Res<FontRegistry>,
    i18n: Res<I18n>,
    mut labels: Query<(Ref<FontTarget>, &mut Text)>,
) {
    for (target, mut text) in &mut labels {
        let value = match *target {
            FontTarget::Interface if target.is_added() || active.is_changed() => match active_selection(&active) {
                FontSelection::SystemFamily { family } => family,
                _ => i18n.t("settings-general-font-auto"),
            },
            FontTarget::Lyrics if target.is_added() || preferences.is_changed() => {
                lyric_label(effective_lyric_font(&preferences.lyric_font, &registry), &i18n)
            }
            _ => continue,
        };
        text.set_if_neq(Text::new(value));
    }
}

#[derive(Event)]
pub(super) struct OpenFontDialog(FontTarget);

#[derive(Clone, Debug)]
enum InitialFont {
    Interface(FontSelection),
    Lyrics(LyricFont),
}

#[derive(Event, Clone, Debug)]
pub(super) struct MountFontDialog {
    parent: Entity,
    initial: InitialFont,
}
#[derive(Component)]
pub(super) struct FontDialogRoot;
#[derive(Component, Default)]
pub(super) struct FontDialogPending {
    mounting: bool,
}
#[derive(Component)]
struct FontTaskBody;
#[derive(Component)]
struct FontTaskFooter;
#[derive(Event)]
pub(super) struct CloseFontDialog;

pub(super) fn on_open_font_dialog(event: On<OpenFontDialog>, mut commands: Commands) {
    let target = event.event().0;
    commands.queue(move |world: &mut World| {
        if world
            .query_filtered::<Entity, With<FontDialogRoot>>()
            .iter(world)
            .next()
            .is_some()
        {
            return;
        }
        let Ok(parent) = world
            .query_filtered::<Entity, With<crate::ui::popup::PopupLayer>>()
            .single(world)
        else {
            return;
        };
        let icons = world.resource::<ResSvgIcons>().icons.clone();
        let i18n = world.resource::<I18n>().clone();
        let mut commands = world.commands();
        let (panel, slots) = font_dialog_shell(&mut commands, parent);
        commands
            .entity(slots.header)
            .insert(ui_widget::design_system::dialog_heading(
                i18n.t(target.dialog_title()),
                i18n.t("close"),
                icons.x(),
            ));
        match target {
            FontTarget::Interface => {
                commands
                    .entity(slots.body)
                    .with_child(super::settings_tab_loading_content(i18n));
                load_font_selection(world, panel, slots.body);
            }
            FontTarget::Lyrics => {
                let initial = effective_lyric_font(
                    &world.resource::<Preferences>().lyric_font,
                    world.resource::<FontRegistry>(),
                )
                .clone();
                world.commands().trigger(MountFontDialog {
                    parent: panel,
                    initial: InitialFont::Lyrics(initial),
                });
            }
        }
    });
}

fn font_dialog_shell(commands: &mut Commands, parent: Entity) -> (Entity, ui_widget::design_system::DialogShell) {
    let (root, panel, slots) = ui_widget::spawn_task_dialog_slots(commands, parent, 760.0, 720.0);
    commands.entity(root).insert(ui_widget::ManagedDialogClose).observe(
        |_: On<ui_widget::RequestDialogClose>, mut commands: Commands| {
            commands.trigger(CloseFontDialog);
        },
    );
    commands
        .entity(panel)
        .insert((FontDialogRoot, FontDialogPending::default()));
    commands.entity(slots.footer).insert(Visibility::Hidden);
    (panel, slots)
}

fn load_font_selection(world: &mut World, root: Entity, body: Entity) {
    world.commands().trigger(AsyncTask::spawn(async move |ivk| {
        let result = ivk.get_frontend_settings().await;
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            if world.get::<FontDialogPending>(root).is_none() {
                return;
            }
            match result {
                Ok(settings) => world.trigger(MountFontDialog {
                    parent: root,
                    initial: InitialFont::Interface(settings.font_selection),
                }),
                Err(error) => {
                    warn!(%error, "failed to load font selection");
                    let i18n = world.resource::<I18n>().clone();
                    let message = i18n.t("navigation-load-failed");
                    world.entity_mut(root).remove::<FontDialogPending>();
                    world
                        .entity_mut(body)
                        .despawn_children()
                        .with_child((Text::new(message), ThemeTextColor(tokens::TEXT_MUTED)));
                }
            }
        });
        Ok(cq)
    }));
}

pub(super) fn on_close_font_dialog(
    _: On<CloseFontDialog>,
    mut commands: Commands,
    mut states: Query<&mut FontDialogState>,
    roots: Query<(Entity, &ChildOf), With<FontDialogRoot>>,
) {
    for mut state in &mut states {
        state.finished = true;
    }
    for (panel, parent) in &roots {
        commands.entity(panel).remove::<FontDialogPending>();
        let overlay = parent.parent();
        commands.entity(overlay).insert(Visibility::Hidden);
        commands.trigger(crate::plugin::DeferredTask::next(move |commands| {
            commands.entity(overlay).try_despawn();
        }));
    }
}

/// 字体弹窗会话编号分配器，仅由 [`super::SettingsPlugin`] 持有。
#[derive(Resource, Default)]
pub(super) struct FontDialogSessionCounter {
    next: u64,
}

impl FontDialogSessionCounter {
    fn allocate(&mut self) -> u64 {
        self.next = self.next.saturating_add(1);
        self.next
    }
}

/// 弹窗根业务 wrapper 上的局部状态。
#[derive(Component, Clone, Debug)]
pub(crate) struct FontDialogState {
    pub(crate) session_id: u64,
    pub(crate) generation: u64,
    #[allow(dead_code)] // 保留初始持久化值，供完整会话语义与后续确认流程使用。
    pub(crate) persisted: FontSelection,
    pub(crate) selected: FontSelection,
    pub(crate) explicit_intent: bool,
    pub(crate) preview_handle: Handle<Font>,
    pub(crate) preview_family: Option<String>,
    pub(crate) error_key: Option<&'static str>,
    /// The generation whose success represents an explicit candidate tap.
    /// Initial persisted-value resolution intentionally leaves this empty.
    explicit_intent_generation: Option<u64>,
    finished: bool,
}

impl FontDialogState {
    fn new(persisted: FontSelection, session_id: u64, system_families: &[String]) -> Self {
        Self {
            selected: effective_initial_selection(&persisted, system_families),
            persisted,
            session_id,
            generation: 0,
            explicit_intent: false,
            preview_handle: Handle::default(),
            preview_family: None,
            error_key: None,
            explicit_intent_generation: None,
            finished: false,
        }
    }

    pub(crate) fn accepts(&self, dialog: Entity, result: &FontDialogPreviewResolved) -> bool {
        !self.finished
            && result.dialog == dialog
            && result.session_id == self.session_id
            && result.generation == self.generation
    }

    fn apply_resolution_with_intent(&mut self, result: &FontDialogPreviewResolved, establishes_intent: bool) {
        match &result.result {
            Ok(resolved) => {
                self.selected = result.selection.clone();
                if establishes_intent {
                    self.explicit_intent = true;
                }
                self.preview_handle = resolved.handle.clone();
                self.preview_family.clone_from(&resolved.family);
                self.error_key = None;
            }
            Err(_) => {
                self.error_key = Some("settings-general-font-preview-failed");
            }
        }
    }

    #[cfg(test)]
    fn apply_resolution(&mut self, result: &FontDialogPreviewResolved) {
        self.apply_resolution_with_intent(result, true);
    }

    pub(crate) fn confirm_selection(&self) -> Option<FontSelection> {
        self.explicit_intent.then(|| self.selected.clone())
    }
}

fn active_selection(active: &ActiveUiFont) -> FontSelection {
    match active.source {
        crate::plugin::font_manager::ActiveUiFontSource::SystemFamily => active
            .family
            .as_ref()
            .map(|family| FontSelection::SystemFamily { family: family.clone() })
            .unwrap_or(FontSelection::Auto),
        crate::plugin::font_manager::ActiveUiFontSource::Auto
        | crate::plugin::font_manager::ActiveUiFontSource::ImportedFallback => FontSelection::Auto,
    }
}

fn effective_initial_selection(persisted: &FontSelection, system_families: &[String]) -> FontSelection {
    match persisted {
        FontSelection::SystemFamily { family } if system_families.iter().any(|available| available == family) => {
            persisted.clone()
        }
        FontSelection::Auto | FontSelection::SystemFamily { .. } | FontSelection::Imported { .. } => {
            FontSelection::Auto
        }
    }
}

/// Resolve the persisted effective target after the dialog state exists.
///
/// This observer is registered before any dialog is spawned, so it cannot miss the insertion event.
pub(super) fn on_font_dialog_state_inserted(
    event: On<Insert<FontDialogState>>,
    mut states: Query<&mut FontDialogState>,
    registry: Res<FontRegistry>,
    mut commands: Commands,
) {
    let Ok(mut state) = states.get_mut(event.entity) else {
        return;
    };
    let selection = effective_initial_selection(&state.persisted, registry.system_families());
    state.generation = state.generation.saturating_add(1);
    state.explicit_intent_generation = None;
    commands.trigger(ResolveFontDialogPreview {
        dialog: event.entity,
        session_id: state.session_id,
        generation: state.generation,
        selection,
    });
}

#[derive(Component)]
pub(super) struct FontDialogBodyWrapper;

#[derive(Component)]
pub(super) struct FontDialogPreviewRegion;

#[derive(Component)]
pub(super) struct FontDialogListViewport;

#[derive(Component)]
pub(super) struct FontDialogPreviewSample {
    dialog: Entity,
}

/// 当前实际预览 family 的可见文本标记。
///
#[derive(Component)]
pub(super) struct FontDialogFamilyText {
    dialog: Entity,
}

#[derive(Component)]
pub(super) struct FontDialogErrorText {
    dialog: Entity,
}

#[derive(Component)]
pub(super) struct FontDialogCandidate {
    dialog: Entity,
    selection: FontSelection,
}

/// 字体弹窗确认按钮标记。
#[derive(Component)]
pub(super) struct FontDialogConfirmButton;

struct FontDialogLayoutNodes {
    wrapper: Node,
    preview: Node,
    viewport: Node,
}

fn font_dialog_layout_nodes() -> FontDialogLayoutNodes {
    FontDialogLayoutNodes {
        wrapper: Node {
            display: Display::Flex,
            flex_direction: FlexDirection::Column,
            flex_grow: 1.0,
            min_height: Val::Px(0.0),
            overflow: Overflow::clip(),
            row_gap: Val::Px(12.0),
            ..default()
        },
        preview: Node {
            display: Display::Flex,
            flex_direction: FlexDirection::Column,
            flex_shrink: 0.0,
            row_gap: Val::Px(6.0),
            padding: UiRect::all(Val::Px(12.0)),
            border: UiRect::all(Val::Px(1.0)),
            border_radius: BorderRadius::all(Val::Px(8.0)),
            ..default()
        },
        viewport: Node {
            display: Display::Flex,
            flex_direction: FlexDirection::Column,
            flex_grow: 1.0,
            min_height: Val::Px(0.0),
            overflow: Overflow::scroll_y(),
            row_gap: Val::Px(4.0),
            ..default()
        },
    }
}

fn release_request_for_removed_state(state: &FontDialogState) -> ReleaseFontDialogPreview {
    ReleaseFontDialogPreview {
        session_id: state.session_id,
    }
}

fn candidate_surface(label: String) -> impl Bundle {
    let (button, hovered, tab, mut classes) =
        ui_widget::design_system::button_root(ui_widget::design_system::ButtonKind::Ghost);
    classes.add("font-candidate");
    (
        button,
        hovered,
        tab,
        classes,
        Node {
            width: Val::Percent(100.0),
            min_height: Val::Px(38.0),
            display: Display::Flex,
            align_items: AlignItems::Center,
            padding: UiRect::axes(Val::Px(12.0), Val::Px(8.0)),
            border_radius: BorderRadius::all(Val::Px(6.0)),
            ..default()
        },
        children![(
            Text::new(label),
            TextFont {
                font_size: bevy::text::FontSize::Px(14.0),
                ..default()
            },
            ui_widget::ThemedText
        )],
    )
}

fn candidate_button(dialog: Entity, session_id: u64, selection: FontSelection, label: String) -> impl Bundle {
    let candidate_selection = selection.clone();
    (
        candidate_surface(label),
        FontDialogCandidate { dialog, selection },
        observe(
            move |_event: On<TapActivate>, mut states: Query<&mut FontDialogState>, mut commands: Commands| {
                let Ok(mut state) = states.get_mut(dialog) else {
                    return;
                };
                if state.finished {
                    return;
                }
                state.generation = state.generation.saturating_add(1);
                state.explicit_intent_generation = Some(state.generation);
                commands.trigger(ResolveFontDialogPreview {
                    dialog,
                    session_id,
                    generation: state.generation,
                    selection: candidate_selection.clone(),
                });
            },
        ),
    )
}

// Lyrics use the system collection directly, so only the interface picker owns a preview asset.
#[derive(Component)]
struct LyricDraft(Option<LyricFont>);
#[derive(Component)]
struct LyricCandidate(LyricFont);

fn preview_lyric(
    event: On<TapActivate>,
    candidates: Query<&LyricCandidate>,
    checked: Query<Entity, (With<LyricCandidate>, With<bevy::ui::Checked>)>,
    mut draft: Single<&mut LyricDraft>,
    mut sample: Single<&mut TextFont, With<FontDialogPreviewSample>>,
    mut label: Single<&mut Text, With<FontDialogFamilyText>>,
    active: Res<ActiveUiFont>,
    i18n: Res<I18n>,
    mut commands: Commands,
) {
    let Ok(choice) = candidates.get(event.entity) else {
        return;
    };
    draft.0 = Some(choice.0.clone());
    if checked.contains(event.entity) {
        return;
    }
    sample.font = lyric_font_source(&choice.0, &active);
    label.0 = lyric_label(&choice.0, &i18n);
    for entity in &checked {
        commands.entity(entity).remove::<bevy::ui::Checked>();
    }
    commands.entity(event.entity).insert(bevy::ui::Checked);
}

/// Mounts the existing candidate/preview UI into its task panel.
pub(super) fn on_mount_font_dialog(
    event: On<MountFontDialog>,
    mut commands: Commands,
    mut counter: ResMut<FontDialogSessionCounter>,
    mut pending: Query<(&mut FontDialogPending, &ui_widget::design_system::DialogShell)>,
    registry: Res<FontRegistry>,
    active_font: Res<ActiveUiFont>,
    i18n: Res<I18n>,
) {
    let Ok((mut pending, slots)) = pending.get_mut(event.parent) else {
        return;
    };
    if pending.mounting {
        return;
    }
    pending.mounting = true;
    commands.entity(event.parent).remove::<FontDialogPending>();
    commands.entity(slots.body).despawn_children();
    let session_id = counter.allocate();
    let families = registry.system_families().to_vec();
    let initial = event.initial.clone();
    let initial_selection = active_selection(&active_font);
    let preview_label = i18n.t("settings-general-font-preview-label");
    let preview_sample = i18n.t("settings-general-font-preview-sample");
    let preview_failed = i18n.t("settings-general-font-preview-failed");
    let auto_label = i18n.t("settings-general-font-auto");
    let (initial_family_label, preview_font) = match &initial {
        InitialFont::Interface(_) => (
            active_font.family.clone().unwrap_or_else(|| auto_label.clone()),
            FontSource::Handle(active_font.handle.clone()),
        ),
        InitialFont::Lyrics(choice) => (lyric_label(choice, &i18n), lyric_font_source(choice, &active_font)),
    };
    let cancel_label = i18n.t("settings-general-font-dialog-cancel");
    let confirm_label = i18n.t("settings-general-font-dialog-confirm");
    let layout = font_dialog_layout_nodes();
    let active_font = active_font.clone();
    let i18n = i18n.clone();
    let body = move |body: &mut ChildSpawner| {
        let mut wrapper = body.spawn((FontDialogBodyWrapper, layout.wrapper));
        match &initial {
            InitialFont::Interface(persisted) => {
                let mut state = FontDialogState::new(persisted.clone(), session_id, &families);
                state.selected = initial_selection.clone();
                state.preview_handle = active_font.handle;
                state.preview_family = active_font.family;
                wrapper.insert(state);
            }
            InitialFont::Lyrics(_) => {
                wrapper.insert(LyricDraft(None));
            }
        }
        let dialog = wrapper.id();
        wrapper.with_children(move |content| {
            content
                .spawn((
                    FontDialogPreviewRegion,
                    layout.preview,
                    ThemeBackgroundColor(tokens::BG_SECONDARY),
                    ThemeBorderColor(tokens::BORDER),
                ))
                .with_children(|preview| {
                    preview.spawn((
                        Text::new(preview_label),
                        TextFont {
                            font_size: bevy::text::FontSize::Px(12.0),
                            weight: bevy::text::FontWeight::SEMIBOLD,
                            ..default()
                        },
                        ThemeTextColor(tokens::TEXT_MUTED),
                    ));
                    preview.spawn((
                        FontDialogFamilyText { dialog },
                        Text::new(initial_family_label),
                        TextFont {
                            font_size: bevy::text::FontSize::Px(12.0),
                            ..default()
                        },
                        ThemeTextColor(tokens::TEXT_SECONDARY),
                    ));
                    preview.spawn((
                        FontDialogPreviewSample { dialog },
                        FontPreviewText,
                        Text::new(preview_sample),
                        TextFont {
                            font: preview_font,
                            font_size: FontSize::Px(20.0),
                            ..default()
                        },
                        ThemeTextColor(tokens::TEXT_PRIMARY),
                    ));
                    preview.spawn((
                        FontDialogErrorText { dialog },
                        Text::new(preview_failed),
                        TextFont {
                            font_size: bevy::text::FontSize::Px(12.0),
                            ..default()
                        },
                        ThemeTextColor(tokens::COLOR_DANGER),
                        Visibility::Hidden,
                    ));
                });

            content
                .spawn((
                    FontDialogListViewport,
                    layout.viewport,
                    ui_widget::EnhancedScroll,
                    ScrollPosition::default(),
                    OverscrollBehavior::Contain,
                ))
                .with_children(|list| {
                    if let InitialFont::Lyrics(current) = initial {
                        let choices = [LyricFont::Auto, LyricFont::Interface]
                            .into_iter()
                            .chain(families.into_iter().map(LyricFont::Family));
                        for choice in choices {
                            let selected = choice == current;
                            let mut candidate = list.spawn((
                                candidate_surface(lyric_label(&choice, &i18n)),
                                LyricCandidate(choice),
                                observe(preview_lyric),
                            ));
                            if selected {
                                candidate.insert(bevy::ui::Checked);
                            }
                        }
                        return;
                    }
                    let mut auto = list.spawn(candidate_button(dialog, session_id, FontSelection::Auto, auto_label));
                    if initial_selection == FontSelection::Auto {
                        auto.insert(bevy::ui::Checked);
                    }
                    for family in families {
                        let selection = FontSelection::SystemFamily { family: family.clone() };
                        let selected = initial_selection == selection;
                        let mut candidate = list.spawn(candidate_button(dialog, session_id, selection, family));
                        if selected {
                            candidate.insert(bevy::ui::Checked);
                        }
                    }
                });
        });
    };
    let footer = move |footer: &mut ChildSpawner| {
        footer.spawn((
            ui_widget::design_system::labelled_button(
                (cancel_label).into(),
                ui_widget::design_system::ButtonKind::Secondary,
                None,
            ),
            observe(|_event: On<Activate>, mut commands: Commands| {
                commands.trigger(CloseFontDialog);
            }),
        ));
        footer.spawn((
            ui_widget::design_system::labelled_button(
                (confirm_label).into(),
                ui_widget::design_system::ButtonKind::Primary,
                None,
            ),
            (
                FontDialogConfirmButton,
                observe(
                    |_event: On<Activate>,
                     mut states: Query<&mut FontDialogState>,
                     lyrics: Query<&LyricDraft>,
                     mut commands: Commands| {
                        if let Ok(draft) = lyrics.single() {
                            commands.trigger(CloseFontDialog);
                            let Some(choice) = draft.0.clone() else { return };
                            commands.queue(move |world: &mut World| {
                                if world.resource::<Preferences>().lyric_font != choice {
                                    world.resource_mut::<Preferences>().lyric_font = choice;
                                    preferences::save(world);
                                }
                            });
                            return;
                        }
                        let Ok(mut state) = states.single_mut() else {
                            return;
                        };
                        if state.finished {
                            return;
                        }
                        let selection = state.confirm_selection();
                        state.finished = true;
                        commands.trigger(CloseFontDialog);
                        let Some(selection) = selection else {
                            return;
                        };
                        commands.trigger(AsyncTask::spawn(async move |ivk| {
                            let result = ivk
                                .set_font_selection(SetFontSelectionInvoke {
                                    font_selection: selection.clone(),
                                })
                                .await;
                            let mut cq = CommandQueue::default();
                            cq.push(move |world: &mut World| match result {
                                Ok(()) => {
                                    world.commands().trigger(SwitchFontEvent { selection });
                                }
                                Err(error) => {
                                    warn!(error = %error, "Failed to save font selection");
                                    world.commands().trigger(WarningEvent {
                                        i18n_key: "settings-general-font-save-failed".into(),
                                        args: std::collections::HashMap::new(),
                                    });
                                }
                            });
                            Ok(cq)
                        }));
                    },
                ),
            ),
        ));
    };
    commands.entity(slots.body).insert((
        FontTaskBody,
        Node {
            width: percent(100),
            flex_grow: 1.0,
            min_height: px(0),
            overflow: Overflow::hidden(),
            ..default()
        },
        Children::spawn(SpawnWith(body)),
    ));
    commands.entity(slots.footer).insert((
        FontTaskFooter,
        Visibility::Inherited,
        Children::spawn(SpawnWith(footer)),
    ));
}

/// 只接受当前弹窗、当前会话和当前 generation 的候选结果。
pub(super) fn on_font_dialog_preview_resolved(
    event: On<FontDialogPreviewResolved>,
    mut states: Query<&mut FontDialogState>,
    mut previews: Query<(&FontDialogPreviewSample, &mut TextFont)>,
    mut family_texts: Query<(&FontDialogFamilyText, &mut Text)>,
    mut errors: Query<(&FontDialogErrorText, &mut Visibility)>,
    candidates: Query<(Entity, &FontDialogCandidate)>,
    i18n: Option<Res<I18n>>,
    mut commands: Commands,
) {
    let result = event.event();
    let Ok(mut state) = states.get_mut(result.dialog) else {
        return;
    };
    if !state.accepts(result.dialog, result) {
        return;
    }
    let establishes_intent = state.explicit_intent_generation == Some(result.generation);
    state.explicit_intent_generation = None;
    state.apply_resolution_with_intent(result, establishes_intent);
    let selected = state.selected.clone();
    let preview_handle = state.preview_handle.clone();
    let preview_family = state.preview_family.clone();
    let failed = state.error_key.is_some();

    for (marker, mut text_font) in &mut previews {
        if marker.dialog == result.dialog {
            text_font.font = FontSource::Handle(preview_handle.clone());
        }
    }
    if !failed {
        let family_label = preview_family.unwrap_or_else(|| {
            i18n.as_ref()
                .map(|i18n| i18n.t("settings-general-font-auto"))
                .unwrap_or_default()
        });
        for (marker, mut text) in &mut family_texts {
            if marker.dialog == result.dialog {
                text.0.clone_from(&family_label);
            }
        }
    }
    for (marker, mut visibility) in &mut errors {
        if marker.dialog == result.dialog {
            *visibility = if failed {
                Visibility::Inherited
            } else {
                Visibility::Hidden
            };
        }
    }
    for (entity, candidate) in &candidates {
        if candidate.dialog != result.dialog {
            continue;
        }
        if candidate.selection == selected {
            commands.entity(entity).insert(bevy::ui::Checked);
        } else {
            commands.entity(entity).remove::<bevy::ui::Checked>();
        }
    }
}

/// 状态组件在 wrapper 销毁前触发，精确释放该弹窗会话的唯一候选 owner。
pub(super) fn on_font_dialog_state_removed(
    event: On<Remove<FontDialogState>>,
    states: Query<&FontDialogState>,
    mut commands: Commands,
) {
    let Ok(state) = states.get(event.entity) else {
        return;
    };
    commands.trigger(release_request_for_removed_state(state));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        i18n::build_i18n,
        invoke_sender::InvokeSender,
        plugin::{
            AsyncTask,
            font_manager::{ActiveUiFontSource, FontDialogPreviewFailure, ResolvedFontDialogPreview},
            svg_icon::{Icons, ResSvgIcons},
        },
        ui::ui_event::WarningEvent,
    };
    use bevy::asset::AssetApp;
    use bevy_resvg::vector::asset::SvgAsset;
    use lianyin_share::structs::invoke::Ivk;
    use tokio::sync::mpsc;
    use ui_widget::TapActivate;

    #[derive(Resource, Default)]
    struct PreviewRequests(Vec<ResolveFontDialogPreview>);

    #[derive(Resource, Default)]
    struct ReleasedSessions(Vec<u64>);

    #[derive(Resource, Default)]
    struct CapturedAsyncTasks(Vec<AsyncTask>);

    #[derive(Resource, Default)]
    struct ConfirmEvents {
        closes: usize,
        switches: Vec<FontSelection>,
        warnings: Vec<String>,
    }

    fn record_preview_request(event: On<ResolveFontDialogPreview>, mut requests: ResMut<PreviewRequests>) {
        requests.0.push(event.event().clone());
    }

    fn record_release(event: On<ReleaseFontDialogPreview>, mut releases: ResMut<ReleasedSessions>) {
        releases.0.push(event.session_id);
    }

    fn capture_async_task(mut event: On<AsyncTask>, mut tasks: ResMut<CapturedAsyncTasks>) {
        tasks.0.push(AsyncTask(event.0.take()));
    }

    fn record_close(_event: On<CloseFontDialog>, mut events: ResMut<ConfirmEvents>) {
        events.closes += 1;
    }

    fn record_switch(event: On<crate::plugin::font_manager::SwitchFontEvent>, mut events: ResMut<ConfirmEvents>) {
        events.switches.push(event.selection.clone());
    }

    fn record_warning(event: On<WarningEvent>, mut events: ResMut<ConfirmEvents>) {
        events.warnings.push(event.i18n_key.clone());
    }

    fn test_font_handle(world: &mut World, seed: u8) -> Handle<Font> {
        if !world.contains_resource::<Assets<Font>>() {
            world.insert_resource(Assets::<Font>::default());
        }
        world.resource_mut::<Assets<Font>>().add(Font::from_bytes(vec![seed]))
    }

    fn dialog_builder_app(active_family: &str, active_handle: Handle<Font>) -> App {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default()));
        app.init_asset::<SvgAsset>();
        app.init_resource::<FontDialogSessionCounter>()
            .init_resource::<FontRegistry>()
            .init_resource::<PreviewRequests>()
            .insert_resource(build_i18n("en"))
            .add_observer(on_mount_font_dialog)
            .add_observer(on_font_dialog_state_inserted)
            .add_observer(on_font_dialog_preview_resolved)
            .add_observer(record_preview_request);
        let asset_server = app.world().resource::<AssetServer>().clone();
        app.insert_resource(ResSvgIcons {
            icons: Icons::new(asset_server),
        });
        let mut active_font = ActiveUiFont::default();
        active_font.family = Some(active_family.to_string());
        active_font.source = ActiveUiFontSource::SystemFamily;
        active_font.handle = active_handle;
        app.insert_resource(active_font);
        let parent = app.world_mut().spawn_empty().id();
        font_dialog_shell(&mut app.world_mut().commands(), parent);
        app.world_mut().flush();
        app
    }

    fn mount_page_fixture(app: &mut App, persisted: FontSelection) {
        let parent = app
            .world_mut()
            .query_filtered::<Entity, With<FontDialogRoot>>()
            .single(app.world())
            .unwrap();
        app.world_mut().trigger(MountFontDialog {
            parent,
            initial: InitialFont::Interface(persisted),
        });
    }

    fn routed_page_app() -> App {
        use crate::router_setup::test_support::TestNavigationPlugin;
        let mut bootstrap = App::new();
        let handle = test_font_handle(bootstrap.world_mut(), 103);
        let mut app = dialog_builder_app("Active", handle);
        let standalone = app
            .world_mut()
            .query_filtered::<Entity, With<FontDialogRoot>>()
            .single(app.world())
            .unwrap();
        let overlay = app.world().get::<ChildOf>(standalone).unwrap().parent();
        app.world_mut().despawn(overlay);
        app.add_plugins((TestNavigationPlugin, ui_widget::DialogPlugin))
            .init_resource::<CapturedAsyncTasks>()
            .init_resource::<ReleasedSessions>()
            .add_observer(capture_async_task)
            .add_observer(on_font_dialog_state_removed)
            .add_observer(record_release)
            .add_observer(on_close_font_dialog)
            .add_observer(on_open_font_dialog);
        crate::plugin::async_task::install_deferred_tasks(&mut app);
        app.update();
        app
    }

    fn take_page_read(app: &mut App) -> AsyncTask {
        app.world_mut().resource_mut::<CapturedAsyncTasks>().0.remove(0)
    }

    fn finish_page_read(app: &mut App, mut read: AsyncTask) {
        let task = read.0.take().unwrap();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut cq = runtime.block_on(async move {
            let (ivk_tx, mut ivk_rx) = mpsc::channel(1);
            let response = tokio::spawn(async move {
                let Some(Ivk::GetFrontendSettings(reply)) = ivk_rx.recv().await else {
                    panic!("font page reads frontend settings through Invoke");
                };
                reply
                    .send(Ok(lianyin_share::structs::settings::FrontendSettings::default()))
                    .unwrap();
            });
            let cq = task(InvokeSender { ivk_tx }).await.unwrap();
            response.await.unwrap();
            cq
        });
        cq.apply(app.world_mut());
        app.update();
    }

    #[test]
    fn lyric_font_preview_commits_only_the_lyric_preference_on_confirmation() {
        use crate::router_setup::{R_HOME, push_page_fixture, test_support::settle_navigation};
        let mut app = routed_page_app();
        app.init_resource::<Preferences>();
        push_page_fixture(app.world_mut(), R_HOME, PageArgs::new());
        settle_navigation(&mut app);
        app.world_mut().trigger(OpenFontDialog(FontTarget::Lyrics));
        app.update();
        let choice = app
            .world_mut()
            .query::<(Entity, &LyricCandidate)>()
            .iter(app.world())
            .find(|(_, candidate)| candidate.0 == LyricFont::Interface)
            .unwrap()
            .0;
        app.world_mut().trigger(TapActivate { entity: choice });
        app.update();
        assert_eq!(app.world().resource::<Preferences>().lyric_font, LyricFont::Auto);
        assert!(app.world().resource::<CapturedAsyncTasks>().0.is_empty());
        let confirm = confirm_button(app.world_mut());
        app.world_mut().trigger(Activate { entity: confirm });
        app.update();
        assert_eq!(app.world().resource::<Preferences>().lyric_font, LyricFont::Interface);
        assert_eq!(app.world().resource::<CapturedAsyncTasks>().0.len(), 1);
        assert_eq!(app.world().resource::<ActiveUiFont>().family.as_deref(), Some("Active"));
    }

    #[test]
    fn font_dialog_close_releases_preview_and_reentry_starts_a_new_session() {
        use crate::router_setup::{R_HOME, push_page_fixture, test_support::settle_navigation};
        let mut app = routed_page_app();
        push_page_fixture(app.world_mut(), R_HOME, PageArgs::new());
        settle_navigation(&mut app);
        app.world_mut().trigger(OpenFontDialog(FontTarget::Interface));
        settle_navigation(&mut app);
        let read = take_page_read(&mut app);
        finish_page_read(&mut app, read);
        let (owner, session) = app
            .world_mut()
            .query::<(Entity, &FontDialogState)>()
            .single(app.world())
            .map(|(entity, state)| (entity, state.session_id))
            .unwrap();
        app.world_mut().trigger(CloseFontDialog);
        settle_navigation(&mut app);
        assert!(app.world().get::<FontDialogState>(owner).is_none());
        assert_eq!(app.world().resource::<ReleasedSessions>().0, vec![session]);
        app.world_mut().trigger(OpenFontDialog(FontTarget::Interface));
        settle_navigation(&mut app);
        let read = take_page_read(&mut app);
        finish_page_read(&mut app, read);
        let state = app.world_mut().query::<&FontDialogState>().single(app.world()).unwrap();
        assert!(state.session_id > session);
        assert!(!state.explicit_intent);
    }

    #[test]
    fn font_dialog_late_settings_read_cannot_mount_into_a_later_visit() {
        use crate::router_setup::{R_HOME, push_page_fixture, test_support::settle_navigation};
        let mut app = routed_page_app();
        push_page_fixture(app.world_mut(), R_HOME, PageArgs::new());
        settle_navigation(&mut app);
        app.world_mut().trigger(OpenFontDialog(FontTarget::Interface));
        settle_navigation(&mut app);
        let old = take_page_read(&mut app);
        app.world_mut().trigger(CloseFontDialog);
        settle_navigation(&mut app);
        app.world_mut().trigger(OpenFontDialog(FontTarget::Interface));
        settle_navigation(&mut app);
        let fresh = take_page_read(&mut app);
        finish_page_read(&mut app, old);
        assert_eq!(app.world_mut().query::<&FontDialogState>().iter(app.world()).count(), 0);
        assert!(app.world().resource::<PreviewRequests>().0.is_empty());
        finish_page_read(&mut app, fresh);
        assert_eq!(app.world_mut().query::<&FontDialogState>().iter(app.world()).count(), 1);
        assert_eq!(app.world().resource::<PreviewRequests>().0.len(), 1);
    }

    fn confirm_test_app() -> App {
        let mut bootstrap = App::new();
        let active_handle = test_font_handle(bootstrap.world_mut(), 101);
        let mut app = dialog_builder_app("Active Family", active_handle);
        app.init_resource::<CapturedAsyncTasks>()
            .init_resource::<ConfirmEvents>()
            .add_observer(capture_async_task)
            .add_observer(record_close)
            .add_observer(record_switch)
            .add_observer(record_warning);
        mount_page_fixture(&mut app, FontSelection::Auto);
        app.update();
        app
    }

    fn confirm_button(world: &mut World) -> Entity {
        world
            .query_filtered::<Entity, With<FontDialogConfirmButton>>()
            .single(world)
            .expect("production dialog must contain one confirm button")
    }

    fn establish_confirm_intent(world: &mut World, selection: FontSelection) {
        let mut state = world
            .query::<&mut FontDialogState>()
            .single_mut(world)
            .expect("production dialog must contain one state");
        state.selected = selection;
        state.explicit_intent = true;
    }

    fn run_captured_save(app: &mut App, succeeds: bool) -> FontSelection {
        // Confirmation queues the save before Back can mount a fresh General
        // page and queue another read. Consume that production order.
        let mut task = app.world_mut().resource_mut::<CapturedAsyncTasks>().0.remove(0);
        let task = task.0.take().expect("captured async task must contain its future");
        let runtime = tokio::runtime::Runtime::new().expect("tokio runtime");
        let (selection, mut cq) = runtime.block_on(async move {
            let (ivk_tx, mut ivk_rx) = mpsc::channel(1);
            let invoke_sender = InvokeSender { ivk_tx };
            let responder = tokio::spawn(async move {
                let invoke = ivk_rx.recv().await.expect("expected set_font_selection invoke");
                match invoke {
                    Ivk::SetFontSelection(reply, params) => {
                        let selection = params.font_selection;
                        let result = if succeeds {
                            Ok(())
                        } else {
                            Err(anyhow::anyhow!("synthetic save failure"))
                        };
                        reply.send(result).expect("send controlled save result");
                        selection
                    }
                    other => panic!(
                        "expected set_font_selection invoke, got {:?}",
                        std::mem::discriminant(&other)
                    ),
                }
            });
            let cq = task(invoke_sender)
                .await
                .expect("save task must return its result CommandQueue");
            let selection = responder.await.expect("controlled invoke responder must complete");
            (selection, cq)
        });
        cq.apply(app.world_mut());
        app.update();
        selection
    }

    fn is_descendant_of(world: &World, mut entity: Entity, ancestor: Entity) -> bool {
        while let Some(parent) = world.get::<ChildOf>(entity).map(ChildOf::parent) {
            if parent == ancestor {
                return true;
            }
            entity = parent;
        }
        false
    }

    fn family(name: &str) -> FontSelection {
        FontSelection::SystemFamily {
            family: name.to_string(),
        }
    }

    fn resolved(
        dialog: Entity,
        session_id: u64,
        generation: u64,
        selection: FontSelection,
        result: Result<ResolvedFontDialogPreview, FontDialogPreviewFailure>,
    ) -> FontDialogPreviewResolved {
        FontDialogPreviewResolved {
            dialog,
            session_id,
            generation,
            selection,
            result,
        }
    }

    #[test]
    fn font_dialog_ui_stale_persisted_value_requires_explicit_auto_click() {
        let persisted = family("Missing Family");
        let mut state = FontDialogState::new(persisted.clone(), 7, &["Available Family".to_string()]);

        assert_eq!(
            state.persisted, persisted,
            "the original persisted value must remain available for cancel"
        );
        assert_eq!(
            state.selected,
            FontSelection::Auto,
            "an unavailable persisted family displays as Auto"
        );
        assert_eq!(
            state.confirm_selection(),
            None,
            "opening alone must not establish intent"
        );

        state.generation = 1;
        let event = resolved(
            Entity::from_raw_u32(17).expect("non-zero test entity"),
            7,
            1,
            FontSelection::Auto,
            Ok(ResolvedFontDialogPreview {
                family: None,
                handle: Handle::default(),
            }),
        );
        state.apply_resolution(&event);

        assert_eq!(state.confirm_selection(), Some(FontSelection::Auto));
    }

    #[test]
    fn font_dialog_ui_accepts_only_current_dialog_session_and_generation() {
        let dialog = Entity::from_raw_u32(21).expect("non-zero test entity");
        let other_dialog = Entity::from_raw_u32(22).expect("non-zero test entity");
        let mut state = FontDialogState::new(FontSelection::Auto, 9, &[]);
        state.generation = 3;

        let current = resolved(
            dialog,
            9,
            3,
            FontSelection::Auto,
            Err(FontDialogPreviewFailure::ImportedUnsupported),
        );
        assert!(state.accepts(dialog, &current));
        let stale_dialog = resolved(
            other_dialog,
            9,
            3,
            FontSelection::Auto,
            Err(FontDialogPreviewFailure::ImportedUnsupported),
        );
        assert!(!state.accepts(dialog, &stale_dialog));
        let stale_session = resolved(
            dialog,
            8,
            3,
            FontSelection::Auto,
            Err(FontDialogPreviewFailure::ImportedUnsupported),
        );
        assert!(!state.accepts(dialog, &stale_session));
        let stale_generation = resolved(
            dialog,
            9,
            2,
            FontSelection::Auto,
            Err(FontDialogPreviewFailure::ImportedUnsupported),
        );
        assert!(!state.accepts(dialog, &stale_generation));
    }

    #[test]
    fn font_dialog_ui_failed_candidate_preserves_last_successful_selection() {
        let dialog = Entity::from_raw_u32(31).expect("non-zero test entity");
        let mut fonts = Assets::<Font>::default();
        let successful_handle = fonts.add(Font::from_bytes(vec![31]));
        let mut state = FontDialogState::new(FontSelection::Auto, 11, &["Readable".to_string()]);

        state.generation = 1;
        let success = resolved(
            dialog,
            11,
            1,
            family("Readable"),
            Ok(ResolvedFontDialogPreview {
                family: Some("Readable".to_string()),
                handle: successful_handle.clone(),
            }),
        );
        state.apply_resolution(&success);
        assert_eq!(state.selected, family("Readable"));

        state.generation = 2;
        let failure = resolved(
            dialog,
            11,
            2,
            family("Broken"),
            Err(FontDialogPreviewFailure::LoadFailed {
                family: "Broken".to_string(),
                message: "synthetic load failure".to_string(),
            }),
        );
        state.apply_resolution(&failure);

        assert_eq!(state.selected, family("Readable"));
        assert_eq!(state.preview_family.as_deref(), Some("Readable"));
        assert_eq!(state.preview_handle, successful_handle);
        assert_eq!(state.error_key, Some("settings-general-font-preview-failed"));
    }

    #[test]
    fn font_dialog_ui_body_has_fixed_preview_and_only_inner_scroll_viewport() {
        let nodes = font_dialog_layout_nodes();

        assert_eq!(nodes.wrapper.flex_direction, FlexDirection::Column);
        assert_eq!(nodes.wrapper.flex_grow, 1.0);
        assert_eq!(nodes.wrapper.min_height, Val::Px(0.0));
        assert_eq!(nodes.wrapper.overflow, Overflow::clip());
        assert_eq!(nodes.preview.flex_shrink, 0.0);
        assert_eq!(nodes.viewport.flex_grow, 1.0);
        assert_eq!(nodes.viewport.min_height, Val::Px(0.0));
        assert_eq!(nodes.viewport.overflow, Overflow::scroll_y());
    }

    #[test]
    fn font_dialog_ui_close_releases_exact_session_owner() {
        let state = FontDialogState::new(FontSelection::Auto, 41, &[]);
        let release = release_request_for_removed_state(&state);
        assert_eq!(release.session_id, 41);
    }

    #[test]
    fn font_dialog_ui_candidate_uses_tap_activate_not_raw_activate() {
        let mut app = App::new();
        app.init_resource::<PreviewRequests>()
            .add_observer(record_preview_request);
        let dialog = app
            .world_mut()
            .spawn(FontDialogState::new(FontSelection::Auto, 51, &[]))
            .id();
        let candidate = app
            .world_mut()
            .spawn(candidate_button(
                dialog,
                51,
                family("Tap Family"),
                "Tap Family".to_string(),
            ))
            .id();

        app.world_mut().trigger(Activate { entity: candidate });
        app.update();
        assert!(
            app.world().resource::<PreviewRequests>().0.is_empty(),
            "raw Activate must not select a row after a scroll drag"
        );

        app.world_mut().trigger(TapActivate { entity: candidate });
        app.update();
        let requests = &app.world().resource::<PreviewRequests>().0;
        assert_eq!(requests.len(), 1, "a guarded tap must emit exactly one preview request");
        assert_eq!(requests[0].generation, 1);
        assert_eq!(requests[0].selection, family("Tap Family"));
    }

    #[test]
    fn font_picker_is_a_modal_and_preserves_source_history() {
        use crate::router_setup::{PageNavigationState, R_HOME, push_page_fixture, test_support::settle_navigation};
        let mut app = routed_page_app();
        push_page_fixture(app.world_mut(), R_HOME, PageArgs::new());
        settle_navigation(&mut app);
        let source = app
            .world()
            .resource::<PageNavigationState>()
            .current()
            .unwrap()
            .instance();
        app.world_mut().trigger(OpenFontDialog(FontTarget::Interface));
        app.update();
        let read = take_page_read(&mut app);
        finish_page_read(&mut app, read);
        assert_eq!(app.world_mut().query::<&FontDialogState>().iter(app.world()).count(), 1);
        let overlay = {
            let world = app.world_mut();
            let panel = world
                .query_filtered::<Entity, With<FontDialogRoot>>()
                .single(world)
                .unwrap();
            world.get::<ChildOf>(panel).unwrap().parent()
        };
        let state = app.world().resource::<PageNavigationState>();
        assert_eq!(state.current().unwrap().instance(), source);
        assert_eq!(state.depth(), 1);
        app.world_mut()
            .trigger(ui_widget::RequestDialogClose { entity: overlay });
        settle_navigation(&mut app);
        assert_eq!(app.world_mut().query::<&FontDialogState>().iter(app.world()).count(), 0);
        assert_eq!(
            app.world()
                .resource::<PageNavigationState>()
                .current()
                .unwrap()
                .instance(),
            source
        );
    }

    #[test]
    fn font_dialog_ui_open_keeps_active_identity_then_resolves_effective_target_without_intent() {
        let mut bootstrap = App::new();
        let active_handle = test_font_handle(bootstrap.world_mut(), 61);
        let mut app = dialog_builder_app("Active Family", active_handle.clone());

        mount_page_fixture(&mut app, FontSelection::Auto);
        app.update();

        let state = app
            .world_mut()
            .query::<&FontDialogState>()
            .single(app.world())
            .expect("production open must create exactly one dialog state");
        assert_eq!(state.selected, family("Active Family"));
        assert_eq!(state.preview_family.as_deref(), Some("Active Family"));
        assert_eq!(state.preview_handle, active_handle);
        assert!(!state.explicit_intent);

        let requests = &app.world().resource::<PreviewRequests>().0;
        assert_eq!(
            requests.len(),
            1,
            "open must resolve the persisted effective target once"
        );
        assert_eq!(requests[0].selection, FontSelection::Auto);

        let initial_request = requests[0].clone();
        let dialog = initial_request.dialog;
        let generation = initial_request.generation;
        let resolved_handle = test_font_handle(app.world_mut(), 62);
        app.world_mut().trigger(FontDialogPreviewResolved {
            dialog,
            session_id: initial_request.session_id,
            generation,
            selection: FontSelection::Auto,
            result: Ok(ResolvedFontDialogPreview {
                family: Some("Resolved Auto Family".to_string()),
                handle: resolved_handle.clone(),
            }),
        });
        app.update();
        let state = app
            .world()
            .get::<FontDialogState>(dialog)
            .expect("dialog state must remain");
        assert_eq!(state.selected, FontSelection::Auto);
        assert_eq!(state.preview_family.as_deref(), Some("Resolved Auto Family"));
        assert_eq!(state.preview_handle, resolved_handle);
        assert!(
            !state.explicit_intent,
            "initial resolution success must not establish user intent"
        );
    }

    #[test]
    fn font_dialog_ui_production_builder_has_fixed_preview_family_inner_viewport_and_footer() {
        let mut bootstrap = App::new();
        let active_handle = test_font_handle(bootstrap.world_mut(), 71);
        let mut app = dialog_builder_app("Layout Family", active_handle);
        mount_page_fixture(&mut app, FontSelection::Auto);
        app.update();

        let world = app.world_mut();
        let body = world
            .query_filtered::<Entity, With<FontTaskBody>>()
            .single(world)
            .expect("production builder must create one DialogBody");
        let footer = world
            .query_filtered::<Entity, With<FontTaskFooter>>()
            .single(world)
            .expect("production builder must create one footer");
        let wrapper = world
            .query_filtered::<Entity, With<FontDialogBodyWrapper>>()
            .single(world)
            .expect("DialogBody must contain one constrained business wrapper");
        let preview = world
            .query_filtered::<Entity, With<FontDialogPreviewRegion>>()
            .single(world)
            .expect("fixed preview region must exist");
        let family_text = world
            .query_filtered::<Entity, With<FontDialogFamilyText>>()
            .single(world)
            .expect("visible resolved family text must exist");
        let viewport = world
            .query_filtered::<Entity, With<FontDialogListViewport>>()
            .single(world)
            .expect("inner list viewport must exist");

        let body_children = world.get::<Children>(body).expect("DialogBody must own its wrapper");
        assert_eq!(body_children.len(), 1);
        assert_eq!(body_children[0], wrapper);
        assert_eq!(world.get::<ChildOf>(preview).map(ChildOf::parent), Some(wrapper));
        assert_eq!(world.get::<ChildOf>(viewport).map(ChildOf::parent), Some(wrapper));
        assert!(!is_descendant_of(world, preview, viewport));
        assert!(!is_descendant_of(world, family_text, viewport));
        assert!(!is_descendant_of(world, footer, viewport));
        assert!(world.get::<ScrollPosition>(viewport).is_some());
        assert!(matches!(
            world.get::<OverscrollBehavior>(viewport),
            Some(OverscrollBehavior::Contain)
        ));
    }

    #[test]
    fn font_dialog_ui_registered_remove_observer_releases_once_for_exact_session() {
        let mut app = App::new();
        app.init_resource::<ReleasedSessions>()
            .add_observer(on_font_dialog_state_removed)
            .add_observer(record_release);
        let dialog = app
            .world_mut()
            .spawn(FontDialogState::new(FontSelection::Auto, 81, &[]))
            .id();

        app.world_mut().despawn(dialog);
        app.update();
        app.update();

        assert_eq!(app.world().resource::<ReleasedSessions>().0, vec![81]);
    }

    #[test]
    fn font_dialog_ui_result_observer_updates_selection_sample_and_family_text_together() {
        let mut app = App::new();
        app.add_observer(on_font_dialog_preview_resolved);
        let old_handle = test_font_handle(app.world_mut(), 91);
        let new_handle = test_font_handle(app.world_mut(), 92);
        let mut state = FontDialogState::new(FontSelection::Auto, 91, &["New Family".to_string()]);
        state.generation = 1;
        state.preview_handle = old_handle.clone();
        state.preview_family = Some("Old Family".to_string());
        let dialog = app.world_mut().spawn(state).id();
        let sample = app
            .world_mut()
            .spawn((
                FontDialogPreviewSample { dialog },
                TextFont {
                    font: FontSource::Handle(old_handle),
                    ..default()
                },
            ))
            .id();
        let family_label = app
            .world_mut()
            .spawn((FontDialogFamilyText { dialog }, Text::new("Old Family")))
            .id();
        let selected_candidate = app
            .world_mut()
            .spawn(FontDialogCandidate {
                dialog,
                selection: family("New Family"),
            })
            .id();
        let old_candidate = app
            .world_mut()
            .spawn((
                FontDialogCandidate {
                    dialog,
                    selection: FontSelection::Auto,
                },
                bevy::ui::Checked,
            ))
            .id();

        app.world_mut().trigger(resolved(
            dialog,
            91,
            1,
            family("New Family"),
            Ok(ResolvedFontDialogPreview {
                family: Some("New Family".to_string()),
                handle: new_handle.clone(),
            }),
        ));
        app.update();

        let state = app.world().get::<FontDialogState>(dialog).expect("state must remain");
        assert_eq!(state.selected, family("New Family"));
        assert_eq!(state.preview_family.as_deref(), Some("New Family"));
        assert!(app.world().get::<bevy::ui::Checked>(selected_candidate).is_some());
        assert!(app.world().get::<bevy::ui::Checked>(old_candidate).is_none());
        assert!(matches!(
            &app.world().get::<TextFont>(sample).expect("sample font").font,
            FontSource::Handle(handle) if handle == &new_handle
        ));
        assert_eq!(
            app.world().get::<Text>(family_label).expect("family text").0,
            "New Family",
            "visible family text must update in the same accepted result"
        );
    }

    #[test]
    fn font_dialog_mount_consumes_its_pending_target_once() {
        let mut bootstrap = App::new();
        let active = test_font_handle(bootstrap.world_mut(), 102);
        let mut app = dialog_builder_app("Active", active);
        mount_page_fixture(&mut app, FontSelection::Auto);
        mount_page_fixture(&mut app, family("Second Completion"));
        app.update();
        assert_eq!(app.world_mut().query::<&FontDialogState>().iter(app.world()).count(), 1);
        assert_eq!(app.world().resource::<PreviewRequests>().0.len(), 1);
    }

    #[test]
    fn font_dialog_confirm_submits_once() {
        let mut app = confirm_test_app();
        establish_confirm_intent(app.world_mut(), family("Chosen"));
        let button = confirm_button(app.world_mut());
        app.world_mut().trigger(Activate { entity: button });
        app.world_mut().trigger(Activate { entity: button });
        app.update();
        assert_eq!(app.world().resource::<CapturedAsyncTasks>().0.len(), 1);
        assert_eq!(app.world().resource::<ConfirmEvents>().closes, 1);
    }

    #[test]
    fn font_dialog_confirm_without_explicit_intent_closes_without_save() {
        let mut app = confirm_test_app();
        let confirm = confirm_button(app.world_mut());

        app.world_mut().trigger(Activate { entity: confirm });
        app.update();

        let events = app.world().resource::<ConfirmEvents>();
        assert_eq!(events.closes, 1, "confirm must close even when no save is needed");
        assert!(events.switches.is_empty());
        assert!(events.warnings.is_empty());
        assert!(
            app.world().resource::<CapturedAsyncTasks>().0.is_empty(),
            "opening or confirming without explicit intent must not save"
        );
    }

    #[test]
    fn font_dialog_confirm_closes_before_save_result() {
        let mut app = confirm_test_app();
        establish_confirm_intent(app.world_mut(), family("Chosen Family"));
        let confirm = confirm_button(app.world_mut());

        app.world_mut().trigger(Activate { entity: confirm });
        app.update();

        let events = app.world().resource::<ConfirmEvents>();
        assert_eq!(events.closes, 1, "close must be emitted synchronously on confirm");
        assert!(events.switches.is_empty(), "switch must wait for the save result");
        assert_eq!(
            app.world().resource::<CapturedAsyncTasks>().0.len(),
            1,
            "the controlled save task must still be pending"
        );
    }

    #[test]
    fn font_dialog_confirm_success_triggers_exactly_one_switch_after_save() {
        let mut app = confirm_test_app();
        let selection = FontSelection::Auto;
        establish_confirm_intent(app.world_mut(), selection.clone());
        let confirm = confirm_button(app.world_mut());

        app.world_mut().trigger(Activate { entity: confirm });
        app.update();
        assert!(app.world().resource::<ConfirmEvents>().switches.is_empty());

        let invoked_selection = run_captured_save(&mut app, true);

        let events = app.world().resource::<ConfirmEvents>();
        assert_eq!(invoked_selection, selection);
        assert_eq!(events.switches, vec![selection]);
        assert!(events.warnings.is_empty());
    }

    #[test]
    fn font_dialog_confirm_failure_keeps_global_font_and_triggers_localized_warning() {
        let mut app = confirm_test_app();
        let active_before = app.world().resource::<ActiveUiFont>().clone();
        let selection = family("Broken Family");
        establish_confirm_intent(app.world_mut(), selection.clone());
        let confirm = confirm_button(app.world_mut());

        app.world_mut().trigger(Activate { entity: confirm });
        app.update();
        let invoked_selection = run_captured_save(&mut app, false);

        let events = app.world().resource::<ConfirmEvents>();
        let active_after = app.world().resource::<ActiveUiFont>();
        assert_eq!(invoked_selection, selection);
        assert!(events.switches.is_empty(), "failed persistence must not switch fonts");
        assert_eq!(events.warnings, vec!["settings-general-font-save-failed"]);
        assert_eq!(active_after.family, active_before.family);
        assert_eq!(active_after.handle, active_before.handle);
    }
}
