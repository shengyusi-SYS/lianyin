mod file_opening;

use crate::plugin::display_mode::DisplayPreferences;
use bevy::{
    ecs::{
        lifecycle::HookContext,
        relationship::RelatedSpawner,
        spawn::SpawnWith,
        world::{CommandQueue, DeferredWorld},
    },
    prelude::*,
    ui::InteractionDisabled,
    ui_widgets::observe,
};
use bevy_resvg::raster::component::UiSvg;
use bevy_ui_router::prelude::RouteScroll;
use lianyin_share::structs::invoke::{
    DesktopLoginAutostartActualState, DesktopLoginAutostartStatus, InvokeSenderTrait, SetDesktopLoginAutostartInvoke,
    SetDisplayModeInvoke, SetFrameRateLimitInvoke, SetFrontendSettingsInvoke, SetUiScaleInvoke,
};
use lianyin_share::structs::settings::{CloseBehavior, DisplayMode, FrameRateLimit, UiScalePreference};
use ui_widget::{Select, SelectChanged, SelectOption, SelectProps, ThemeTextColor, ThemeToken, spawn_dialog, tokens};

use super::{
    desktop_only_setting_visible, preference_section, settings_row_copy, settings_row_description, settings_row_title,
    settings_row_with_copy, settings_row_with_real_select,
};
use crate::i18n::I18n;
use crate::plugin::AsyncTask;
use crate::plugin::svg_icon::{ResSvgIcons, SvgIconsArc};

use crate::ui::popup::PopupLayer;
use crate::ui::ui_event::WarningEvent;

use crate::ui::widget::setting_row::{
    apply_select_snapshot, save_select_on_change, save_select_with_result, save_switch_with_result,
};
use ui_widget::design_system::{set_checked, set_disabled};

#[derive(Component, Clone, Copy)]
pub(super) enum GeneralSelect {
    Language,
    CloseBehavior,
    RenderBackend,
}

#[derive(Component, Clone, Copy)]
pub(super) enum DisplaySettingControl {
    Mode,
    FrameRate,
    UiScale,
}

fn display_mode_value(mode: DisplayMode) -> &'static str {
    match mode {
        DisplayMode::Normal => "normal",
        DisplayMode::Fullscreen => "fullscreen",
    }
}

fn frame_rate_value(limit: FrameRateLimit) -> &'static str {
    match limit {
        FrameRateLimit::Adaptive => "adaptive",
        FrameRateLimit::Unlimited => "unlimited",
        FrameRateLimit::Fps90 => "90",
        FrameRateLimit::Fps60 => "60",
        FrameRateLimit::Fps30 => "30",
    }
}

fn ui_scale_value(scale: UiScalePreference) -> &'static str {
    match scale {
        UiScalePreference::Percent80 => "80",
        UiScalePreference::Percent90 => "90",
        UiScalePreference::Percent100 => "100",
        UiScalePreference::Percent110 => "110",
        UiScalePreference::Percent125 => "125",
        UiScalePreference::Percent150 => "150",
        UiScalePreference::Percent50 => "50",
        UiScalePreference::Percent200 => "200",
    }
}

fn sync_display_controls(world: &mut World) {
    world
        .run_system_cached(project_display_controls)
        .expect("display projection resources are optional");
}

fn project_display_controls(
    prefs: Option<Res<DisplayPreferences>>,
    mut controls: Query<(Entity, &DisplaySettingControl, &mut Select, Has<InteractionDisabled>)>,
    mut commands: Commands,
) {
    let Some(prefs) = prefs else { return };
    for (entity, kind, mut select, disabled) in &mut controls {
        let (value, busy) = match kind {
            DisplaySettingControl::Mode => (display_mode_value(prefs.display_mode), prefs.saving_display_mode),
            DisplaySettingControl::FrameRate => {
                (frame_rate_value(prefs.frame_rate_limit), prefs.saving_frame_rate_limit)
            }
            DisplaySettingControl::UiScale => (ui_scale_value(prefs.ui_scale), prefs.saving_ui_scale),
        };
        if select.selected.as_deref() != Some(value) {
            select.selected = Some(value.to_owned());
        }
        if disabled != busy {
            if busy {
                commands.entity(entity).insert(InteractionDisabled);
            } else {
                commands.entity(entity).remove::<InteractionDisabled>();
            }
        }
    }
}

pub(super) fn on_display_control_mounted(_ev: On<Insert<DisplaySettingControl>>, mut commands: Commands) {
    commands.queue(sync_display_controls);
}

#[derive(Clone, Copy)]
enum DisplaySettingValue {
    Mode(DisplayMode),
    FrameRate(FrameRateLimit),
    UiScale(UiScalePreference),
}

fn on_display_setting_changed(
    ev: On<SelectChanged>,
    controls: Query<&DisplaySettingControl>,
    mut preferences: ResMut<DisplayPreferences>,
    mut commands: Commands,
) {
    let Ok(&kind) = controls.get(ev.event_target()) else {
        return;
    };
    let value = match (kind, ev.value.as_str()) {
        (DisplaySettingControl::Mode, "normal") => DisplaySettingValue::Mode(DisplayMode::Normal),
        (DisplaySettingControl::Mode, "fullscreen") => DisplaySettingValue::Mode(DisplayMode::Fullscreen),
        (DisplaySettingControl::FrameRate, "adaptive") => DisplaySettingValue::FrameRate(FrameRateLimit::Adaptive),
        (DisplaySettingControl::FrameRate, "unlimited") => DisplaySettingValue::FrameRate(FrameRateLimit::Unlimited),
        (DisplaySettingControl::FrameRate, "90") => DisplaySettingValue::FrameRate(FrameRateLimit::Fps90),
        (DisplaySettingControl::FrameRate, "60") => DisplaySettingValue::FrameRate(FrameRateLimit::Fps60),
        (DisplaySettingControl::FrameRate, "30") => DisplaySettingValue::FrameRate(FrameRateLimit::Fps30),
        (DisplaySettingControl::UiScale, "50") => DisplaySettingValue::UiScale(UiScalePreference::Percent50),
        (DisplaySettingControl::UiScale, "200") => DisplaySettingValue::UiScale(UiScalePreference::Percent200),
        (DisplaySettingControl::UiScale, "80") => DisplaySettingValue::UiScale(UiScalePreference::Percent80),
        (DisplaySettingControl::UiScale, "90") => DisplaySettingValue::UiScale(UiScalePreference::Percent90),
        (DisplaySettingControl::UiScale, "100") => DisplaySettingValue::UiScale(UiScalePreference::Percent100),
        (DisplaySettingControl::UiScale, "110") => DisplaySettingValue::UiScale(UiScalePreference::Percent110),
        (DisplaySettingControl::UiScale, "125") => DisplaySettingValue::UiScale(UiScalePreference::Percent125),
        (DisplaySettingControl::UiScale, "150") => DisplaySettingValue::UiScale(UiScalePreference::Percent150),
        _ => {
            commands.queue(sync_display_controls);
            return;
        }
    };
    let busy = match kind {
        DisplaySettingControl::Mode => &mut preferences.saving_display_mode,
        DisplaySettingControl::FrameRate => &mut preferences.saving_frame_rate_limit,
        DisplaySettingControl::UiScale => &mut preferences.saving_ui_scale,
    };
    commands.queue(sync_display_controls);
    if *busy {
        return;
    }
    *busy = true;
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        // Same-value saves must still apply after a temporary native change.
        let result = match value {
            DisplaySettingValue::Mode(display_mode) => {
                ivk.set_display_mode(SetDisplayModeInvoke { display_mode }).await
            }
            DisplaySettingValue::FrameRate(frame_rate_limit) => {
                ivk.set_frame_rate_limit(SetFrameRateLimitInvoke { frame_rate_limit })
                    .await
            }
            DisplaySettingValue::UiScale(ui_scale) => ivk.set_ui_scale(SetUiScaleInvoke { ui_scale }).await,
        };
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| finish_display_setting_write(world, value, result));
        Ok(cq)
    }));
}

fn finish_display_setting_write(world: &mut World, value: DisplaySettingValue, result: anyhow::Result<()>) {
    {
        let mut prefs = world.resource_mut::<DisplayPreferences>();
        match value {
            DisplaySettingValue::Mode(mode) => {
                prefs.saving_display_mode = false;
                if result.is_ok() {
                    prefs.display_mode = mode;
                }
            }
            DisplaySettingValue::FrameRate(rate) => {
                prefs.saving_frame_rate_limit = false;
                if result.is_ok() {
                    prefs.frame_rate_limit = rate;
                }
            }
            DisplaySettingValue::UiScale(scale) => {
                prefs.saving_ui_scale = false;
                if result.is_ok() {
                    prefs.ui_scale = scale;
                }
            }
        }
    }
    match result {
        Ok(()) => {
            let applied = match value {
                DisplaySettingValue::Mode(mode) => crate::plugin::display_mode::apply(world, mode),
                DisplaySettingValue::FrameRate(rate) => crate::plugin::frame_rate_limit::apply(world, rate),
                DisplaySettingValue::UiScale(scale) => crate::plugin::ui_scale::apply(world, scale),
            };
            if let Err(error) = applied {
                warn!(%error, "display preference saved but could not be applied");
                crate::plugin::display_mode::application_failed(world);
            }
        }
        Err(error) => {
            warn!(%error, "could not save display preference");
            world.trigger(WarningEvent {
                i18n_key: "settings-general-display-save-failed".into(),
                args: Default::default(),
            });
        }
    }
    sync_display_controls(world);
}

pub(super) fn ui_scale_row(i18n: &I18n, icons: &SvgIconsArc) -> impl Bundle {
    display_setting_row(i18n, icons.chevron_down(), DisplaySettingControl::UiScale, true)
}

fn display_setting_row(i18n: &I18n, chevron: UiSvg, kind: DisplaySettingControl, is_last: bool) -> impl Bundle {
    let (label, description, options) = match kind {
        DisplaySettingControl::Mode => (
            "settings-general-display-mode",
            "settings-general-display-mode-desc",
            vec![
                SelectOption::new(
                    "normal",
                    i18n.t(if cfg!(any(target_os = "android", target_os = "ios")) {
                        "settings-general-display-normal"
                    } else {
                        "settings-general-display-windowed"
                    }),
                ),
                SelectOption::new("fullscreen", i18n.t("settings-general-display-fullscreen")),
            ],
        ),
        DisplaySettingControl::FrameRate => (
            "settings-general-frame-rate-limit",
            "settings-general-frame-rate-limit-desc",
            vec![
                SelectOption::new("adaptive", i18n.t("settings-general-frame-rate-adaptive")),
                SelectOption::new("unlimited", i18n.t("settings-general-frame-rate-unlimited")),
                SelectOption::new("90", i18n.t("settings-general-frame-rate-90")),
                SelectOption::new("60", i18n.t("settings-general-frame-rate-60")),
                SelectOption::new("30", i18n.t("settings-general-frame-rate-30")),
            ],
        ),
        DisplaySettingControl::UiScale => (
            "settings-general-ui-scale",
            "settings-general-ui-scale-desc",
            ["50", "80", "90", "100", "110", "125", "150", "200"]
                .into_iter()
                .map(|value| SelectOption::new(value, format!("{value}%")))
                .collect(),
        ),
    };
    settings_row_with_real_select(
        i18n.t(label),
        i18n.t(description),
        SelectProps {
            options,
            chevron: Some(chevron.0),
            ..Default::default()
        },
        (kind, ui_widget::ControlledSelect, observe(on_display_setting_changed)),
        is_last,
    )
}

/// 标记：通用设置已挂载
#[derive(Component)]
pub(crate) struct GeneralSettingsMounted;

#[derive(Component)]
#[component(on_add = load_login_autostart)]
struct DesktopLoginAutostartSwitch;

#[derive(Component)]
pub struct DesktopLoginAutostartSecondaryText;

/// 语言 Select 中的 "跟随系统" 占位值。
const LANGUAGE_FOLLOW_SYSTEM_VALUE: &str = "__follow_system__";
const CLOSE_BEHAVIOR_EXIT_VALUE: &str = "exit";
const CLOSE_BEHAVIOR_TRAY_VALUE: &str = "tray";

fn close_behavior_select_value(close_behavior: CloseBehavior) -> &'static str {
    match close_behavior {
        CloseBehavior::Exit => CLOSE_BEHAVIOR_EXIT_VALUE,
        CloseBehavior::Tray => CLOSE_BEHAVIOR_TRAY_VALUE,
    }
}

fn parse_close_behavior_select_value(value: &str) -> Option<CloseBehavior> {
    match value {
        CLOSE_BEHAVIOR_EXIT_VALUE => Some(CloseBehavior::Exit),
        CLOSE_BEHAVIOR_TRAY_VALUE => Some(CloseBehavior::Tray),
        _ => None,
    }
}

pub(crate) fn general_tab_content(i18n: &I18n, icons: SvgIconsArc) -> impl Bundle {
    let mut language_options = vec![SelectOption::new(
        LANGUAGE_FOLLOW_SYSTEM_VALUE,
        i18n.t("settings-general-language-follow-system"),
    )];
    for entry in crate::i18n::LOCALES {
        language_options.push(SelectOption::new(entry.code, entry.display_name));
    }

    let desktop_visible = desktop_only_setting_visible(cfg!(any(target_os = "android", target_os = "ios")));
    let language_row = settings_row_with_real_select(
        i18n.t("settings-general-language"),
        i18n.t("settings-language-changed-body"),
        SelectProps {
            options: language_options,
            chevron: Some(icons.chevron_down().0),
            selected: None,
            placeholder: i18n.t("settings-general-language-follow-system"),
            ..Default::default()
        },
        (
            GeneralSelect::Language,
            InteractionDisabled,
            save_select_with_result(
                "settings-general-display-save-failed",
                |key| {
                    if key == LANGUAGE_FOLLOW_SYSTEM_VALUE {
                        Some(LANGUAGE_FOLLOW_SYSTEM_VALUE)
                    } else {
                        crate::i18n::LOCALES
                            .iter()
                            .find(|entry| entry.code == key)
                            .map(|entry| entry.code)
                    }
                },
                |ivk, key| async move {
                    let locale = (key != LANGUAGE_FOLLOW_SYSTEM_VALUE).then(|| key.to_string());
                    ivk.set_frontend_settings(SetFrontendSettingsInvoke::Locale(locale))
                        .await?;
                    Ok(key)
                },
                |world, entity, key| {
                    apply_select_snapshot(world, entity, key);
                    show_language_changed_dialog(world);
                },
            ),
        ),
        true,
    );
    let close_behavior_row = settings_row_with_real_select(
        i18n.t("settings-general-close-behavior"),
        i18n.t("settings-general-close-behavior-desc"),
        SelectProps {
            options: vec![
                SelectOption::new(
                    CLOSE_BEHAVIOR_EXIT_VALUE,
                    i18n.t("settings-general-close-behavior-exit"),
                ),
                SelectOption::new(
                    CLOSE_BEHAVIOR_TRAY_VALUE,
                    i18n.t("settings-general-close-behavior-tray"),
                ),
            ],
            selected: None,
            placeholder: i18n.t("settings-general-close-behavior-tray"),
            chevron: Some(icons.chevron_down().0),
            ..Default::default()
        },
        (
            GeneralSelect::CloseBehavior,
            InteractionDisabled,
            save_select_on_change(
                "settings-general-display-save-failed",
                parse_close_behavior_select_value,
                |ivk, behavior| async move {
                    ivk.set_frontend_settings(SetFrontendSettingsInvoke::CloseBehavior(behavior))
                        .await?;
                    Ok(close_behavior_select_value(behavior))
                },
            ),
        ),
        false,
    );
    let cli_row = super::desktop_integration::cli_row(i18n);
    let autostart_row = desktop_login_autostart_row(i18n);
    let render_backend_row = cfg!(target_os = "windows").then(|| super::renderer::row(i18n, icons.chevron_down()));
    let display_mode_row = display_setting_row(i18n, icons.chevron_down(), DisplaySettingControl::Mode, false);
    let frame_rate_row = display_setting_row(
        i18n,
        icons.chevron_down(),
        DisplaySettingControl::FrameRate,
        render_backend_row.is_none(),
    );
    let language_title = i18n.t("settings-general-section-language");
    let display_title = i18n.t("settings-general-section-display");
    let window_title = i18n.t("settings-general-section-window");
    let playback = file_opening::section(i18n, desktop_visible, &icons);

    (
        GeneralSettingsMounted,
        Name::new("settings_general"),
        bevy_flair::prelude::ClassList::new("ly-preferences-list"),
        super::settings_preferences_body(20.0),
        RouteScroll::new("body"),
        Children::spawn(SpawnWith(move |sections: &mut RelatedSpawner<ChildOf>| {
            sections.spawn(preference_section(language_title, children![language_row]));
            sections.spawn(preference_section(
                display_title,
                Children::spawn(SpawnWith(move |rows: &mut RelatedSpawner<ChildOf>| {
                    rows.spawn(display_mode_row);
                    rows.spawn(frame_rate_row);
                    if let Some(row) = render_backend_row {
                        rows.spawn(row);
                    }
                })),
            ));
            sections.spawn(playback);
            if desktop_visible {
                sections.spawn(preference_section(
                    window_title,
                    Children::spawn(SpawnWith(move |rows: &mut RelatedSpawner<ChildOf>| {
                        rows.spawn(close_behavior_row);
                        if let Some(row) = cli_row {
                            rows.spawn(row);
                        }
                        rows.spawn(autostart_row);
                    })),
                ));
            }
        })),
    )
}

fn desktop_login_autostart_row(i18n: &I18n) -> impl Bundle {
    let label = i18n.t("settings-general-login-autostart");
    settings_row_with_copy(
        settings_row_copy(
            settings_row_title(label.clone()),
            (
                DesktopLoginAutostartSecondaryText,
                settings_row_description(i18n.t("settings-general-login-autostart-desc")),
            ),
        ),
        ui_widget::design_system::switch_control(
            label,
            (
                DesktopLoginAutostartSwitch,
                InteractionDisabled,
                save_switch_with_result(
                    |enabled| {
                        if enabled {
                            "settings-general-login-autostart-enable-failed"
                        } else {
                            "settings-general-login-autostart-disable-failed"
                        }
                    },
                    |ivk, enabled| async move {
                        ivk.set_desktop_login_autostart(SetDesktopLoginAutostartInvoke { enabled })
                            .await
                    },
                    apply_login_autostart,
                ),
            ),
        ),
        true,
    )
}

/// 通用设置挂载后加载设置并更新控件状态
pub(crate) fn on_general_mounted(event: On<Insert<GeneralSettingsMounted>>, mut commands: Commands) {
    let owner = event.entity;
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let result = ivk.get_frontend_settings().await;
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            if world.get::<GeneralSettingsMounted>(owner).is_none() {
                return;
            }
            let settings = match result {
                Ok(settings) => settings,
                Err(error) => {
                    warn!(%error, "Failed to load general preferences");
                    world.trigger(WarningEvent {
                        i18n_key: "settings-preferences-load-failed".into(),
                        args: default(),
                    });
                    return;
                }
            };
            for (entity, control) in super::settings_controls::<GeneralSelect>(world, owner) {
                let value = match control {
                    GeneralSelect::Language => settings.locale.as_deref().unwrap_or(LANGUAGE_FOLLOW_SYSTEM_VALUE),
                    GeneralSelect::CloseBehavior => close_behavior_select_value(settings.close_behavior),
                    GeneralSelect::RenderBackend => crate::render_backend::value(
                        crate::render_backend::supported_preference(settings.render_backend),
                    ),
                };
                apply_select_snapshot(world, entity, value);
                set_disabled(world, entity, false);
            }
        });
        Ok(cq)
    }));
}

// 跟随桌面控件单独读取。系统集成较慢或失败时，其他设置仍然可用。
fn load_login_autostart(mut world: DeferredWorld, context: HookContext) {
    let switch = context.entity;
    world.commands().trigger(AsyncTask::spawn(async move |ivk| {
        let result = ivk.get_desktop_login_autostart_status().await;
        let mut queue = CommandQueue::default();
        queue.push(move |world: &mut World| {
            if world.get::<DesktopLoginAutostartSwitch>(switch).is_none() {
                return;
            }
            match result {
                Ok(status) => apply_login_autostart(world, switch, status),
                Err(error) => {
                    warn!(%error, "Failed to read desktop login autostart");
                    autostart_description(
                        world,
                        switch,
                        "settings-general-login-autostart-unknown",
                        tokens::COLOR_DANGER,
                    );
                }
            }
        });
        Ok(queue)
    }));
}

fn apply_login_autostart(world: &mut World, switch: Entity, status: DesktopLoginAutostartStatus) {
    let checked = matches!(status.actual_state, DesktopLoginAutostartActualState::Enabled);
    let enabled = status.can_modify
        && matches!(
            status.actual_state,
            DesktopLoginAutostartActualState::Enabled
                | DesktopLoginAutostartActualState::Disabled
                | DesktopLoginAutostartActualState::DisabledByOs
                | DesktopLoginAutostartActualState::Mismatched { .. }
                | DesktopLoginAutostartActualState::Broken { .. }
        );
    let (secondary_key, secondary_color): (&str, ThemeToken) = match (status.can_modify, &status.actual_state) {
        (false, _) => ("settings-general-login-autostart-unavailable", tokens::COLOR_DANGER),
        (_, DesktopLoginAutostartActualState::Enabled | DesktopLoginAutostartActualState::Disabled) => {
            ("settings-general-login-autostart-desc", tokens::TEXT_MUTED)
        }
        (_, DesktopLoginAutostartActualState::DisabledByOs) => {
            ("settings-general-login-autostart-disabled-by-os", tokens::COLOR_WARNING)
        }
        (_, DesktopLoginAutostartActualState::Mismatched { .. }) => {
            ("settings-general-login-autostart-repairable", tokens::COLOR_WARNING)
        }
        (_, DesktopLoginAutostartActualState::Broken { .. }) => {
            ("settings-general-login-autostart-broken", tokens::COLOR_WARNING)
        }
        (_, DesktopLoginAutostartActualState::Unknown(_)) => {
            ("settings-general-login-autostart-unknown", tokens::COLOR_DANGER)
        }
        (_, _) => ("settings-general-login-autostart-unknown", tokens::COLOR_DANGER),
    };

    set_checked(world, switch, checked);
    set_disabled(world, switch, !enabled);
    autostart_description(world, switch, secondary_key, secondary_color);
}

fn autostart_description(world: &mut World, switch: Entity, key: &str, color: ThemeToken) {
    let mut parents = world.query::<&ChildOf>();
    let Some(description) = parents
        .query(world)
        .iter_ancestors(switch)
        .find(|&id| world.get::<GeneralSettingsMounted>(id).is_some())
        .and_then(|owner| super::settings_scene_descendant::<DesktopLoginAutostartSecondaryText>(world, owner))
    else {
        return;
    };
    let label = world.resource::<I18n>().t(key);
    if let Some(mut text) = world.get_mut::<Text>(description) {
        text.set_if_neq(Text::new(label));
    }
    world.entity_mut(description).insert(ThemeTextColor(color));
}

#[cfg(test)]
mod tests {
    use lianyin_share::structs::settings::CloseBehavior;

    use super::{close_behavior_select_value, parse_close_behavior_select_value};

    #[test]
    fn frame_rate_limit_failed_save_releases_gate_without_applying() {
        use super::*;
        #[derive(Resource, Default)]
        struct Warnings(Vec<String>);
        let mut world = World::new();
        world.init_resource::<Warnings>();
        world.add_observer(|event: On<WarningEvent>, mut warnings: ResMut<Warnings>| {
            warnings.0.push(event.i18n_key.clone());
        });
        let settings = lianyin_share::structs::settings::FrontendSettings::default();
        let mut preferences = DisplayPreferences::from(&settings);
        preferences.saving_frame_rate_limit = true;
        world.insert_resource(preferences);
        world.insert_resource(bevy_framepace::FramepaceSettings::default().with_limiter(bevy_framepace::Limiter::Off));
        finish_display_setting_write(
            &mut world,
            DisplaySettingValue::FrameRate(FrameRateLimit::Fps30),
            Err(anyhow::anyhow!("save failed")),
        );
        let preferences = world.resource::<DisplayPreferences>();
        assert!(!preferences.saving_frame_rate_limit);
        assert_eq!(preferences.frame_rate_limit, FrameRateLimit::Adaptive);
        assert!(matches!(
            world.resource::<bevy_framepace::FramepaceSettings>().limiter,
            bevy_framepace::Limiter::Off
        ));
        assert_eq!(world.resource::<Warnings>().0, ["settings-general-display-save-failed"]);
    }

    #[test]
    fn frame_rate_limit_apply_failure_retains_saved_preference_and_allows_retry() {
        use super::*;
        let mut world = World::new();
        let settings = lianyin_share::structs::settings::FrontendSettings::default();
        let mut preferences = DisplayPreferences::from(&settings);
        preferences.saving_frame_rate_limit = true;
        world.insert_resource(preferences);
        // No limiter resource: persistence succeeded but the adapter is unavailable.
        finish_display_setting_write(
            &mut world,
            DisplaySettingValue::FrameRate(FrameRateLimit::Fps60),
            Ok(()),
        );
        assert_eq!(
            world.resource::<DisplayPreferences>().frame_rate_limit,
            FrameRateLimit::Fps60
        );
        assert!(!world.resource::<DisplayPreferences>().saving_frame_rate_limit);
    }

    #[test]
    fn frame_rate_limit_success_applies_without_changing_display_preference() {
        use super::*;
        let mut world = World::new();
        let settings = lianyin_share::structs::settings::FrontendSettings {
            display_mode: DisplayMode::Fullscreen,
            ..Default::default()
        };
        let mut preferences = DisplayPreferences::from(&settings);
        preferences.saving_frame_rate_limit = true;
        world.insert_resource(preferences);
        world.insert_resource(bevy_framepace::FramepaceSettings::default());
        finish_display_setting_write(
            &mut world,
            DisplaySettingValue::FrameRate(FrameRateLimit::Fps60),
            Ok(()),
        );
        let preferences = world.resource::<DisplayPreferences>();
        assert!(!preferences.saving_frame_rate_limit);
        assert_eq!(preferences.frame_rate_limit, FrameRateLimit::Fps60);
        assert_eq!(preferences.display_mode, DisplayMode::Fullscreen);
        assert!(matches!(
            world.resource::<bevy_framepace::FramepaceSettings>().limiter,
            bevy_framepace::Limiter::Manual(_)
        ));
    }

    #[test]
    fn close_behavior_select_values_match_persisted_variants() {
        assert_eq!(close_behavior_select_value(CloseBehavior::Exit), "exit");
        assert_eq!(close_behavior_select_value(CloseBehavior::Tray), "tray");
    }

    #[test]
    fn close_behavior_select_value_parser_rejects_unknown_values() {
        assert_eq!(parse_close_behavior_select_value("exit"), Some(CloseBehavior::Exit));
        assert_eq!(parse_close_behavior_select_value("tray"), Some(CloseBehavior::Tray));
        assert_eq!(parse_close_behavior_select_value("minimize"), None);
    }
}

/// 语言变更后弹出"重启后生效"提示
fn show_language_changed_dialog(world: &mut World) {
    let (popup_layer, title, body, close_button) = {
        let mut q = world.query_filtered::<Entity, With<PopupLayer>>();
        let Ok(popup) = q.single(world) else {
            warn!("PopupLayer not found; skip language-changed dialog");
            return;
        };
        let i18n = world.resource::<I18n>();
        let title = i18n.t("settings-language-changed-title");
        let body_text = i18n.t("settings-language-changed-body");
        let icons = world.resource::<ResSvgIcons>();
        (popup, title, body_text, (i18n.t("close"), icons.icons.x()))
    };

    let mut commands = world.commands();
    spawn_dialog(
        &mut commands,
        popup_layer,
        &title,
        360.0,
        close_button,
        bevy::ecs::spawn::SpawnWith(move |b: &mut ChildSpawner| {
            b.spawn((
                Text::new(body),
                TextFont {
                    font_size: bevy::text::FontSize::Px(14.0),
                    ..default()
                },
                ThemeTextColor(tokens::TEXT_PRIMARY),
            ));
        }),
    );
}
