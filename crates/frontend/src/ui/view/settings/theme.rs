mod preview;

use bevy::{
    color::{Luminance, Mix},
    ecs::{system::NonSendMarker, world::CommandQueue},
    prelude::*,
    ui_widgets::observe,
    window::PrimaryWindow,
};
use lianyin_share::structs::{
    invoke::{InvokeSenderTrait, SetFrontendSettingsInvoke},
    settings::FrontendSettings,
};
use material_colors::{color::Rgb, hct::Hct};
use ui_widget::design_system as ds;
use ui_widget::{TapActivate, TextInputProps, TextInputValue, ThemeId, UiTheme, theme::ThemeProps, tokens};

use crate::{
    i18n::I18n,
    plugin::{AsyncTask, svg_icon::SvgIconsArc},
    ui::{
        layout::ShellGlassPane,
        ui_event::WarningEvent,
        view::player::panels::{ParameterGroup, mount_shell_glass},
    },
};

use super::{
    font_dialog::{FontTarget, font_row},
    preference_section,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Mode {
    System,
    #[default]
    Light,
    Dark,
}

impl Mode {
    fn saved_id(self) -> &'static str {
        match self {
            Self::System => "System",
            Self::Light => "LightFlat",
            Self::Dark => "DarkFlat",
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Choice {
    mode: Mode,
    accent: Option<[u8; 3]>,
}

#[derive(Resource, Default)]
pub(crate) struct Appearance {
    pub(crate) choice: Choice,
    saved: Choice,
    saving: bool,
    system: ThemeId,
}

impl Appearance {
    pub(crate) fn from_settings(settings: &FrontendSettings) -> Self {
        let mode = match settings.theme_id.as_str() {
            "System" => Mode::System,
            "DarkFlat" => Mode::Dark,
            _ => Mode::Light,
        };
        let choice = Choice {
            mode,
            accent: settings.theme_accent,
        };
        Self {
            choice,
            saved: choice,
            ..default()
        }
    }

    pub(crate) fn theme(&self) -> UiTheme {
        let id = match self.choice.mode {
            Mode::System => self.system,
            Mode::Light => ThemeId::LightFlat,
            Mode::Dark => ThemeId::DarkFlat,
        };
        theme_for(id, self.choice.accent)
    }
}

fn theme_for(id: ThemeId, accent: Option<[u8; 3]>) -> UiTheme {
    let mut theme = UiTheme::from_id(id);
    if let Some([red, green, blue]) = accent {
        let seed: Hct = Rgb::new(red, green, blue).into();
        let dark = id == ThemeId::DarkFlat;
        let color_at = |tone| {
            let rgb: Rgb = Hct::from(seed.get_hue(), seed.get_chroma(), tone).into();
            Color::srgb_u8(rgb.red, rgb.green, rgb.blue)
        };
        let accent = color_at(if dark { 82.0 } else { 31.0 });
        let surface = theme.color(&tokens::BG_CARD);
        let on_accent = theme.color(&tokens::TEXT_ON_ACCENT);
        theme.merge(ThemeProps {
            color: [
                (tokens::ACCENT, accent),
                (tokens::ACCENT_DIM, surface.mix(&accent, 0.12)),
                (tokens::ACCENT_ACTIVE, surface.mix(&accent, 0.19)),
                (tokens::BUTTON_ACCENT_TEXT, accent),
                (tokens::BUTTON_PRIMARY_BG, accent),
                (tokens::BUTTON_PRIMARY_TEXT, on_accent),
                (tokens::BUTTON_PRIMARY_BG_HOVER, accent.darker(0.04)),
                (tokens::BUTTON_PRIMARY_BG_PRESSED, accent.darker(0.08)),
                (tokens::INPUT_BORDER_FOCUS, accent),
            ]
            .into_iter()
            .collect(),
        });
    }
    theme
}

#[derive(Component, Clone, Copy)]
enum ThemeOption {
    Mode(Mode),
    Accent(Option<[u8; 3]>),
}

impl ThemeOption {
    fn selected(&self, choice: Choice) -> bool {
        match self {
            Self::Mode(mode) => *mode == choice.mode,
            Self::Accent(accent) => *accent == choice.accent,
        }
    }
}

#[derive(Component)]
struct ThemeAccentInput;

#[derive(Component)]
struct ThemeCustomEditor;

pub(crate) fn theme_tab_content(i18n: I18n, icons: SvgIconsArc, active: Choice) -> impl Bundle {
    let initial_accent = active
        .accent
        .map_or_else(String::new, |[r, g, b]| format!("#{r:02x}{g:02x}{b:02x}"));
    (
        Name::new("settings_theme"),
        bevy_flair::prelude::ClassList::new("ly-preferences-list"),
        super::settings_preferences_body(20.0),
        Children::spawn(SpawnWith(move |parent: &mut ChildSpawner| {
            parent.spawn(preference_section(
                i18n.t("settings-theme-heading"),
                children![(
                    preview_group(),
                    children![
                        super::settings_row_title(i18n.t("settings-theme-mode")),
                        preview::modes(i18n.clone(), &icons, active),
                        super::settings_row_title(i18n.t("settings-theme-accent")),
                        preview::swatches(i18n.clone(), &icons, active),
                        (
                            Text::new(i18n.t("settings-theme-accent-description")),
                            ui_widget::ui_text_font(13.0),
                            bevy::text::LineHeight::Px(20.8),
                            ui_widget::ThemeTextColor(ui_widget::tokens::TEXT_MUTED)
                        ),
                        (
                            ThemeCustomEditor,
                            Node {
                                display: Display::None,
                                align_items: AlignItems::Center,
                                column_gap: Val::Px(8.0),
                                ..default()
                            },
                            children![
                                (
                                    ThemeAccentInput,
                                    ui_widget::text_input_with_props(TextInputProps {
                                        initial_value: initial_accent,
                                        placeholder: "#RRGGBB".into(),
                                        width: Val::Px(132.0),
                                        min_width: Val::Px(100.0),
                                        max_characters: Some(7),
                                        ..default()
                                    }),
                                ),
                                (
                                    ds::labelled_button(i18n.t("confirm"), ds::ButtonKind::Secondary, None),
                                    observe(select_custom_accent)
                                ),
                            ],
                        ),
                    ]
                )],
            ));
            parent.spawn(preference_section(
                i18n.t("settings-appearance-text"),
                children![
                    font_row(&i18n, FontTarget::Interface),
                    super::general::ui_scale_row(&i18n, &icons),
                ],
            ));
            let label = i18n.t("player-word-lyrics");
            parent.spawn(preference_section(
                i18n.t("settings-appearance-lyrics"),
                children![
                    font_row(&i18n, FontTarget::Lyrics),
                    super::settings_row_with_switch(
                        label,
                        "",
                        crate::ui::view::player::panels::word_lyrics_toggle(),
                        true
                    ),
                ],
            ));
            parent.spawn(super::preference_section_content(
                i18n.t("settings-appearance-glass"),
                (
                    ParameterGroup::default(),
                    Node {
                        flex_wrap: FlexWrap::Wrap,
                        align_items: AlignItems::Start,
                        row_gap: Val::Px(12.0),
                        column_gap: Val::Px(12.0),
                        flex_shrink: 0.0,
                        ..default()
                    },
                    children![
                        glass_column(ShellGlassPane::Playback, i18n.clone(), icons.clone()),
                        glass_column(ShellGlassPane::Navigation, i18n, icons),
                    ],
                ),
            ));
        })),
    )
}

fn glass_column(pane: ShellGlassPane, i18n: I18n, icons: SvgIconsArc) -> impl Bundle {
    (
        Node {
            flex_basis: Val::Px(240.0),
            flex_grow: 1.0,
            min_width: Val::ZERO,
            flex_direction: FlexDirection::Column,
            ..default()
        },
        children![(
            super::preference_card(),
            Children::spawn(SpawnWith(move |card: &mut ChildSpawner| {
                mount_shell_glass(&mut card.spawn(Node::default()), pane, &icons, &i18n);
            })),
        )],
    )
}

fn preview_group() -> impl Bundle {
    (
        Node {
            flex_shrink: 0.0,
            flex_direction: FlexDirection::Column,
            min_width: Val::ZERO,
            row_gap: Val::Px(12.0),
            ..default()
        },
        bevy_flair::prelude::ClassList::new("ly-theme-preview-group"),
    )
}

fn toggle_custom_editor(_ev: On<TapActivate>, mut editors: Query<&mut Node, With<ThemeCustomEditor>>) {
    if let Ok(mut node) = editors.single_mut() {
        node.display = if node.display == Display::None {
            Display::Flex
        } else {
            Display::None
        };
    }
}

fn select_theme_option(
    ev: On<TapActivate>,
    options: Query<&ThemeOption>,
    mut appearance: ResMut<Appearance>,
    mut commands: Commands,
) {
    let Ok(option) = options.get(ev.entity) else { return };
    let mut choice = appearance.choice;
    match option {
        ThemeOption::Mode(mode) => choice.mode = *mode,
        ThemeOption::Accent(accent) => choice.accent = *accent,
    }
    if choice != appearance.choice {
        appearance.choice = choice;
        commands.queue(save_appearance);
    }
}

fn select_custom_accent(
    _ev: On<TapActivate>,
    inputs: Query<&TextInputValue, With<ThemeAccentInput>>,
    mut appearance: ResMut<Appearance>,
    mut commands: Commands,
) {
    let Ok(value) = inputs.single() else { return };
    let input = value.0.trim().trim_start_matches('#');
    let color = (input.len() == 6).then(|| Srgba::hex(input).ok()).flatten();
    if let Some(color) = color {
        let accent = Some([color.red, color.green, color.blue].map(|part| (part * 255.0).round() as u8));
        if appearance.choice.accent != accent {
            appearance.choice.accent = accent;
            commands.queue(save_appearance);
        }
    } else {
        commands.trigger(WarningEvent {
            i18n_key: "settings-theme-invalid-accent".into(),
            args: default(),
        });
    }
}

pub(crate) fn install(app: &mut App) {
    app.add_systems(PreUpdate, (sync_system_theme, sync_appearance).chain());
}

fn sync_system_theme(
    _main_thread: NonSendMarker,
    #[cfg(not(any(target_os = "android", target_os = "ios")))] windows: Query<Entity, With<PrimaryWindow>>,
    #[cfg(not(any(target_os = "android", target_os = "ios")))] mut opened: MessageReader<bevy::window::WindowCreated>,
    #[cfg(not(any(target_os = "android", target_os = "ios")))] mut changed: MessageReader<
        bevy::window::WindowThemeChanged,
    >,
    #[cfg(target_os = "linux")] mut focused: MessageReader<bevy::window::WindowFocused>,
    #[cfg(target_os = "ios")] handles: Query<&bevy::window::RawHandleWrapper, With<PrimaryWindow>>,
    mut appearance: ResMut<Appearance>,
) {
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    let dark = {
        let Ok(window) = windows.single() else { return };
        let new_window = opened.read().any(|event| event.window == window);
        #[cfg(target_os = "linux")]
        let refresh = new_window || focused.read().any(|event| event.window == window && event.focused);
        #[cfg(not(target_os = "linux"))]
        let refresh = new_window;
        let event = changed.read().filter(|event| event.window == window).last();
        if let Some(event) = event {
            Some(event.theme == bevy::window::WindowTheme::Dark)
        } else if refresh {
            desktop_system_dark(window)
        } else {
            None
        }
    };
    #[cfg(target_os = "android")]
    let dark = (appearance.choice.mode == Mode::System)
        .then(|| bevy::android::ANDROID_APP.get())
        .flatten()
        .map(|app| {
            app.config().ui_mode_night() == winit::platform::android::activity::ndk::configuration::UiModeNight::Yes
        });
    #[cfg(target_os = "ios")]
    let dark = (appearance.choice.mode == Mode::System)
        .then(|| handles.single().ok().and_then(crate::plugin::ios::system_dark))
        .flatten();
    if let Some(dark) = dark {
        let theme = if dark { ThemeId::DarkFlat } else { ThemeId::LightFlat };
        if appearance.system != theme {
            appearance.system = theme;
        }
    }
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn desktop_system_dark(window: Entity) -> Option<bool> {
    let native = bevy::winit::WINIT_WINDOWS.with_borrow(|windows| {
        windows
            .get_window(window)
            .and_then(|window| window.theme())
            .map(|theme| theme == winit::window::Theme::Dark)
    });
    #[cfg(target_os = "linux")]
    if native.is_none() {
        use gtk::gio::{self, prelude::SettingsExt};
        let schema = gio::SettingsSchemaSource::default()?.lookup("org.gnome.desktop.interface", true)?;
        if schema.has_key("color-scheme") {
            return Some(
                gio::Settings::new_full(&schema, None::<&gio::SettingsBackend>, None).string("color-scheme")
                    == "prefer-dark",
            );
        }
    }
    native
}

fn sync_appearance(
    appearance: Res<Appearance>,
    mut last_theme: Local<Option<(Choice, ThemeId)>>,
    mut preview: preview::PreviewUpdates,
    mut commands: Commands,
) {
    let system = if appearance.choice.mode == Mode::System {
        appearance.system
    } else {
        ThemeId::default()
    };
    let current = (appearance.choice, system);
    if *last_theme == Some(current) {
        return;
    }
    *last_theme = Some(current);
    commands.insert_resource(appearance.theme());
    preview.apply(appearance.choice);
}

fn save_appearance(world: &mut World) {
    let mut appearance = world.resource_mut::<Appearance>();
    let choice = appearance.choice;
    if appearance.saving || choice == appearance.saved {
        return;
    }
    appearance.saving = true;
    world.commands().trigger(AsyncTask::spawn(move |ivk| async move {
        let result = ivk
            .set_frontend_settings(SetFrontendSettingsInvoke::Theme {
                id: choice.mode.saved_id().to_owned(),
                accent: choice.accent,
            })
            .await;
        let mut queue = CommandQueue::default();
        queue.push(move |world: &mut World| {
            {
                let mut appearance = world.resource_mut::<Appearance>();
                appearance.saving = false;
                if result.is_ok() {
                    appearance.saved = choice;
                } else if appearance.choice == choice {
                    appearance.choice = appearance.saved;
                }
            }
            if let Err(error) = result {
                warn!(%error, "could not save appearance");
                world.trigger(WarningEvent {
                    i18n_key: "settings-theme-save-failed".into(),
                    args: default(),
                });
            }
            save_appearance(world);
        });
        Ok(queue)
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_light_float_uses_the_current_light_theme_and_keeps_the_accent() {
        let settings = FrontendSettings {
            theme_id: "LightFloat".into(),
            theme_accent: Some([27, 118, 122]),
            ..default()
        };
        let appearance = Appearance::from_settings(&settings);
        assert_eq!(appearance.choice.mode.saved_id(), "LightFlat");
        assert_eq!(appearance.choice.accent, settings.theme_accent);
        assert_eq!(appearance.theme().id(), ThemeId::LightFlat);
    }
}
