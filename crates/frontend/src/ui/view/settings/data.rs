//! 设置页 — 数据 Tab
//!
//! 按播放缓存、封面和资料维护组织数据设置；低频重置收在高级管理中。

pub(super) mod logs;
mod update_policy;

use crate::ui::widget::setting_row::{apply_select_snapshot, apply_switch_snapshot, save_switch_on_change};
use crate::{
    plugin::{AsyncTask, svg_icon::SvgIconsArc},
    ui::{popup::PopupLayer, widget::statistics::format_file_size},
};
use bevy::{
    ecs::{relationship::RelatedSpawner, world::CommandQueue},
    prelude::*,
    ui_widgets::observe,
};
use fluent_bundle::FluentArgs;
use lianyin_share::structs::invoke::{
    ClearDbTableInvoke, DbStats, DbTableKind, FactoryResetInvoke, FactoryResetMode, InvokeSenderTrait,
    SetAuxiliaryPreferenceInvoke, SetSkipLossyUpscalesInvoke,
};
use lianyin_share::structs::library::LibraryRetention;
use ui_widget::{ThemeTextColor, controls::toast::ShowToast, tokens};

use super::{
    preference_group, preference_section, settings_row, settings_row_copy, settings_row_description, settings_row_title,
};
use ui_widget::design_system::{self as ds, ButtonKind};

// ─── Components ─────────────────────────────────────────────────────────────

/// Retained pages own their statistics. Ignore an older read after a cleanup or another activation.
#[derive(Component)]
pub(crate) struct DataTabRoot(u64);
#[derive(Component, Default)]
struct CatalogCleanupScope(Option<String>);

/// 与当前页面统计来自同一快照，供整理弹窗构造范围选项。
#[derive(Component)]
pub(super) struct CatalogCleanupLibraries(Vec<lianyin_share::structs::library::LibraryMeta>);

/// 标记统计信息行中的计数文本
#[derive(Component, Clone, Copy)]
struct DataCountText(DataItemKind);

/// 数据项类型
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DataItemKind {
    Music,
    Library,
    MusicList,
    DeviceConfig,
    ZoneConfig,
    Loudness,
    CoverCache,
    AudioCache,
    MainLibraryAudio,
}

impl DataItemKind {
    fn label_key(self) -> &'static str {
        match self {
            Self::Music => "settings-data-metadata",
            Self::Library => "settings-data-library",
            Self::MusicList => "settings-data-musiclists",
            Self::DeviceConfig => "settings-data-device-config",
            Self::ZoneConfig => "settings-data-zone-config",
            Self::Loudness => "settings-data-loudness",
            Self::CoverCache => "settings-data-cover-cache",
            Self::AudioCache => "settings-data-audio-cache",
            Self::MainLibraryAudio => "settings-data-main-library-audio",
        }
    }

    fn quantity(self, stats: &DbStats, i18n: &crate::i18n::I18n) -> String {
        let count = match self {
            Self::Music => stats.music_count,
            Self::Library => stats.library_count,
            Self::MusicList => stats.music_list_count,
            Self::DeviceConfig => stats.device_config_count,
            Self::ZoneConfig => stats.zone_config_count,
            Self::Loudness => stats.loudness_count,
            Self::CoverCache => return format_file_size(stats.cover_cache_size_bytes),
            Self::AudioCache => return format_file_size(stats.audio_cache.bytes),
            Self::MainLibraryAudio => return format_file_size(stats.main_library_audio.bytes),
        };
        let mut args = FluentArgs::new();
        args.set("count", count);
        i18n.t_args("settings-data-count-items", &args)
    }

    fn db_table_kind(self) -> Option<DbTableKind> {
        match self {
            Self::Music | Self::AudioCache | Self::MainLibraryAudio => None,
            Self::Library => Some(DbTableKind::Library),
            Self::MusicList => Some(DbTableKind::MusicList),
            Self::DeviceConfig => Some(DbTableKind::DeviceConfig),
            Self::ZoneConfig => Some(DbTableKind::ZoneConfig),
            Self::Loudness => Some(DbTableKind::Loudness),
            Self::CoverCache => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DataCleanupAction {
    Item(DataItemKind),
    Logs,
    FactoryReset(FactoryResetMode),
}

impl DataCleanupAction {
    fn label_key(self) -> &'static str {
        match self {
            Self::Item(kind) => kind.label_key(),
            Self::Logs => "settings-data-logs",
            Self::FactoryReset(FactoryResetMode::Basic) => "settings-data-basic-reset",
            Self::FactoryReset(FactoryResetMode::Full) => "settings-data-full-reset",
        }
    }

    fn confirmation_key(self) -> &'static str {
        match self {
            Self::Logs => "settings-data-confirm-logs",
            Self::Item(DataItemKind::Music) => "settings-data-confirm-metadata",
            Self::Item(DataItemKind::Library) => "settings-data-confirm-library",
            Self::Item(DataItemKind::MusicList) => "settings-data-confirm-musiclists",
            Self::Item(DataItemKind::DeviceConfig) => "settings-data-confirm-device-config",
            Self::Item(DataItemKind::ZoneConfig) => "settings-data-confirm-zone-config",
            Self::Item(DataItemKind::Loudness) => "settings-data-confirm-loudness",
            Self::Item(DataItemKind::CoverCache) => "settings-data-confirm-cover-cache",
            Self::Item(DataItemKind::AudioCache) => "settings-data-confirm-audio-cache",
            Self::Item(DataItemKind::MainLibraryAudio) => "settings-data-confirm-main-library-audio",
            Self::FactoryReset(FactoryResetMode::Basic) => "settings-data-confirm-basic-reset",
            Self::FactoryReset(FactoryResetMode::Full) => "settings-data-confirm-full-reset",
        }
    }

    fn notice_kind(self) -> DataCleanupNoticeKind {
        match self {
            Self::Item(_) | Self::Logs => DataCleanupNoticeKind::Completed,
            Self::FactoryReset(_) => DataCleanupNoticeKind::Submitted,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DataCleanupNoticeKind {
    Completed,
    Submitted,
}

#[derive(Event)]
pub(super) struct OpenDataCleanupDialog {
    source: Entity,
    action: DataCleanupAction,
}

#[derive(Event)]
pub(super) struct ConfirmDataCleanup {
    action: DataCleanupAction,
    library_id: Option<String>,
}

// ─── 公开接口 ───────────────────────────────────────────────────────────────

/// 构建数据标签页；保存、清理与结果安装仍由现有 observer 负责。
pub(crate) fn data_tab_content(mut stats: DbStats, icons: SvgIconsArc, i18n: crate::i18n::I18n) -> impl Bundle {
    let libraries = std::mem::take(&mut stats.cleanup_libraries);
    let row = |kind, last, action| data_row(&i18n, &stats, &icons, kind, last, action);
    (
        DataTabRoot(0),
        CatalogCleanupLibraries(libraries),
        Name::new("settings_data"),
        bevy_flair::prelude::ClassList::new("ly-preferences-list"),
        super::settings_preferences_body(20.0),
        bevy_ui_router::prelude::RouteScroll::new("body"),
        children![
            preference_section(
                i18n.t("settings-data-heading-audio"),
                children![
                    crate::ui::widget::audio_retention::row(&i18n, None, retention(&stats), Some(icons.chevron_down())),
                    DataSwitch::SkipLossyUpscales.row(&i18n, &stats),
                    row(DataItemKind::MainLibraryAudio, false, "settings-data-clear"),
                    row(DataItemKind::AudioCache, true, "settings-data-clear"),
                ]
            ),
            preference_section(
                i18n.t("settings-data-heading-covers"),
                children![
                    DataSwitch::AutomaticFetch.row(&i18n, &stats),
                    DataSwitch::RetainReferencedCovers.row(&i18n, &stats),
                    row(DataItemKind::CoverCache, true, "settings-data-clear"),
                ]
            ),
            preference_section(
                i18n.t("settings-data-heading-catalog"),
                children![
                    update_policy::row(&i18n, icons.chevron_down(), stats.catalog_update_policy),
                    row(DataItemKind::Music, false, "settings-data-organize"),
                    row(DataItemKind::Loudness, true, "settings-data-clear"),
                ]
            ),
            preference_section(
                i18n.t("settings-data-heading-logs"),
                children![
                    logs::level_row(&i18n, icons.chevron_down()),
                    logs::restart_row(&i18n),
                    logs::actions(i18n.clone(), Some(icons.folder_open())),
                ]
            ),
            (
                ui_widget::CollapsiblePanel { expanded: false },
                Node {
                    flex_direction: FlexDirection::Column,
                    row_gap: Val::Px(8.0),
                    column_gap: Val::Px(8.0),
                    flex_shrink: 0.0,
                    max_width: Val::Px(840.0),
                    ..default()
                },
                children![
                    (
                        ui_widget::CollapsibleHeader,
                        bevy::ui_widgets::Button,
                        bevy::input_focus::tab_navigation::TabIndex(0),
                        ui_widget::cursor::EntityCursor::System(bevy::window::SystemCursorIcon::Pointer),
                        Name::new("data_advanced_toggle"),
                        Node {
                            align_items: AlignItems::Center,
                            justify_content: JustifyContent::SpaceBetween,
                            row_gap: Val::Px(16.0),
                            column_gap: Val::Px(16.0),
                            padding: UiRect::vertical(Val::Px(12.0)),
                            ..default()
                        },
                        children![
                            settings_row_copy(
                                settings_row_title(i18n.t("settings-data-heading-danger")),
                                settings_row_description(i18n.t("settings-data-advanced-desc"))
                            ),
                            (
                                ui_widget::CollapsibleChevron,
                                icons.chevron_down(),
                                Node {
                                    width: Val::Px(16.0),
                                    height: Val::Px(16.0),
                                    flex_shrink: 0.0,
                                    ..default()
                                },
                                ThemeTextColor(tokens::TEXT_MUTED)
                            ),
                        ],
                    ),
                    (
                        ui_widget::CollapsibleContent,
                        Node {
                            flex_direction: FlexDirection::Column,
                            row_gap: Val::Px(16.0),
                            column_gap: Val::Px(16.0),
                            ..default()
                        },
                        children![
                            preference_group(children![
                                row(DataItemKind::Library, false, "settings-data-remove-all"),
                                row(DataItemKind::MusicList, false, "settings-data-delete-all"),
                                row(DataItemKind::DeviceConfig, false, "settings-data-reset"),
                                row(DataItemKind::ZoneConfig, true, "settings-data-reset"),
                            ]),
                            preference_group(children![
                                reset_row(&i18n, FactoryResetMode::Basic),
                                reset_row(&i18n, FactoryResetMode::Full),
                            ]),
                        ],
                    ),
                ],
            ),
        ],
    )
}

fn data_row(
    i18n: &crate::i18n::I18n,
    stats: &DbStats,
    icons: &SvgIconsArc,
    kind: DataItemKind,
    is_last: bool,
    action: &str,
) -> impl Bundle + use<> {
    let action_label = i18n.t(action);
    let count_text = kind.quantity(stats, i18n);
    let cache_link = (kind == DataItemKind::AudioCache).then(|| icons.chevron_right());
    let button_kind = if matches!(
        kind,
        DataItemKind::Library | DataItemKind::MusicList | DataItemKind::DeviceConfig | DataItemKind::ZoneConfig
    ) {
        ButtonKind::Destructive
    } else {
        ButtonKind::Ghost
    };
    settings_row(
        i18n.t(kind.label_key()),
        i18n.t(&format!("{}-desc", kind.label_key())),
        (
            bevy_flair::prelude::ClassList::new("settings-data-actions"),
            Node {
                column_gap: Val::Px(8.0),
                align_items: AlignItems::Center,
                flex_shrink: 0.0,
                ..default()
            },
            Children::spawn(SpawnWith(move |parent: &mut RelatedSpawner<ChildOf>| {
                if let Some(icon) = cache_link {
                    use crate::router_setup::{PageArgs, PageLink, R_SETTINGS_DATA, page_location};
                    let (button, hovered, tab, mut classes) = ds::labelled_button_root(ButtonKind::Ghost);
                    classes.add("settings-cache-entry");
                    parent.spawn((
                        Name::new("settings_audio_cache"),
                        button,
                        hovered,
                        tab,
                        classes,
                        Node::default(),
                        children![
                            (DataCountText(kind), ds::button_label(count_text)),
                            ds::button_icon(icon)
                        ],
                        PageLink::push(page_location(R_SETTINGS_DATA, PageArgs::from([("view", "cache")]))),
                    ));
                } else {
                    parent.spawn((
                        DataCountText(kind),
                        Text::new(count_text),
                        ui_widget::ui_text_font(12.0),
                        ThemeTextColor(tokens::TEXT_MUTED),
                        TextLayout::no_wrap(),
                    ));
                }
                parent.spawn((
                    ds::labelled_button(action_label, button_kind, None),
                    observe(move |ev: On<ui_widget::TapActivate>, mut commands: Commands| {
                        commands.trigger(OpenDataCleanupDialog {
                            source: ev.entity,
                            action: DataCleanupAction::Item(kind),
                        });
                    }),
                ));
            })),
        ),
        is_last,
    )
}

fn reset_row(i18n: &crate::i18n::I18n, mode: FactoryResetMode) -> impl Bundle + use<> {
    let action = DataCleanupAction::FactoryReset(mode);
    let desc = match mode {
        FactoryResetMode::Basic => i18n.t("settings-data-basic-reset-desc"),
        FactoryResetMode::Full => String::new(),
    };
    settings_row(
        i18n.t(action.label_key()),
        desc,
        (
            ds::labelled_button(i18n.t("settings-data-reset"), ButtonKind::Destructive, None),
            observe(move |ev: On<ui_widget::TapActivate>, mut commands: Commands| {
                commands.trigger(OpenDataCleanupDialog {
                    source: ev.entity,
                    action,
                });
            }),
        ),
        mode == FactoryResetMode::Full,
    )
}

pub(super) fn on_open_data_cleanup_dialog(
    ev: On<OpenDataCleanupDialog>,
    mut commands: Commands,
    popup_layers: Query<Entity, With<PopupLayer>>,
    libraries: Query<&CatalogCleanupLibraries, With<DataTabRoot>>,
) {
    let Ok(layer) = popup_layers.single() else { return };
    let action = ev.action;
    let opener = ev.source;
    let libraries = libraries
        .iter()
        .flat_map(|libraries| libraries.0.iter())
        .map(|lib| ui_widget::SelectOption::new(lib.id.clone(), lib.name.clone()))
        .collect::<Vec<_>>();
    commands.queue(move |world: &mut World| {
        if !world.entities().contains(opener) {
            return;
        }
        let i18n = world.resource::<crate::i18n::I18n>().clone();
        let Some(modal) = crate::ui::popup::ordinary_modal(
            world,
            layer,
            opener,
            "data-cleanup",
            i18n.t(action.label_key()),
            Some(i18n.t(action.confirmation_key())),
        ) else {
            return;
        };
        let confirm_key = match action {
            DataCleanupAction::FactoryReset(_)
            | DataCleanupAction::Item(DataItemKind::DeviceConfig | DataItemKind::ZoneConfig) => "settings-data-reset",
            DataCleanupAction::Item(DataItemKind::Library) => "settings-data-remove-all",
            DataCleanupAction::Item(DataItemKind::MusicList) => "settings-data-delete-all",
            DataCleanupAction::Item(DataItemKind::MainLibraryAudio) => "settings-data-delete-audio",
            _ => "settings-data-clear",
        };
        let destructive = matches!(
            action,
            DataCleanupAction::FactoryReset(_)
                | DataCleanupAction::Logs
                | DataCleanupAction::Item(
                    DataItemKind::Library
                        | DataItemKind::MusicList
                        | DataItemKind::DeviceConfig
                        | DataItemKind::ZoneConfig
                        | DataItemKind::MainLibraryAudio
                )
        );
        let scope = matches!(action, DataCleanupAction::Item(DataItemKind::Music)).then(|| {
            let options = std::iter::once(ui_widget::SelectOption::new("", i18n.t("settings-data-scope-all")))
                .chain(libraries)
                .collect();
            let select = world
                .spawn(ui_widget::select(
                    ui_widget::SelectProps {
                        options,
                        selected: Some(String::new()),
                        ..default()
                    },
                    (
                        CatalogCleanupScope::default(),
                        observe(
                            |ev: On<ui_widget::SelectChanged>, mut scopes: Query<&mut CatalogCleanupScope>| {
                                if let Ok(mut scope) = scopes.get_mut(ev.event_target()) {
                                    scope.0 = (!ev.value.is_empty()).then(|| ev.value.clone());
                                }
                            },
                        ),
                    ),
                ))
                .id();
            world
                .spawn((
                    ChildOf(modal.slots.body),
                    Node {
                        align_items: AlignItems::Center,
                        justify_content: JustifyContent::SpaceBetween,
                        column_gap: px(12),
                        ..default()
                    },
                    children![Text::new(i18n.t("settings-data-cleanup-scope"))],
                ))
                .add_child(select);
            select
        });
        let root = modal.root;
        world.spawn((
            ChildOf(modal.slots.footer),
            bevy::input_focus::AutoFocus,
            ds::labelled_button(i18n.t("cancel"), ButtonKind::Ghost, None),
            observe(move |_: On<ui_widget::TapActivate>, mut commands: Commands| {
                commands.trigger(ds::RequestClose { source: root });
            }),
        ));
        world.spawn((
            ChildOf(modal.slots.footer),
            ds::labelled_button(
                i18n.t(confirm_key),
                if destructive {
                    ButtonKind::Destructive
                } else {
                    ButtonKind::Primary
                },
                None,
            ),
            observe(
                move |_: On<ui_widget::TapActivate>, mut commands: Commands, scopes: Query<&CatalogCleanupScope>| {
                    let library_id = scope
                        .and_then(|entity| scopes.get(entity).ok())
                        .and_then(|scope| scope.0.clone());
                    commands.trigger(ConfirmDataCleanup { action, library_id });
                    commands.trigger(ds::RequestClose { source: root });
                },
            ),
        ));
    });
}

pub(super) fn on_confirm_data_cleanup(
    ev: On<ConfirmDataCleanup>,
    mut commands: Commands,
    mut log_state: ResMut<logs::LogActionState>,
    log_files: Option<Res<crate::file_logging::LogFiles>>,
    i18n: Res<crate::i18n::I18n>,
    roots: Query<(Entity, Option<&ChildOf>), With<DataTabRoot>>,
    active: Query<(), With<super::SettingsTabContent>>,
) {
    let page = roots
        .iter()
        .find(|(_, owner)| owner.is_none_or(|owner| active.contains(owner.parent())))
        .map(|(entity, _)| entity);
    let library_id = ev.library_id.clone();
    let action = ev.action;
    let mut args = FluentArgs::new();
    args.set("item", i18n.t(action.label_key()));
    let mut success_message = match action.notice_kind() {
        DataCleanupNoticeKind::Completed => i18n.t_args("settings-data-clear-success", &args),
        DataCleanupNoticeKind::Submitted => i18n.t("settings-data-reset-submitted"),
    };
    let failure_message = i18n.t_args("settings-data-clear-failed", &args);
    if matches!(action, DataCleanupAction::Logs) {
        logs::delete_logs(
            &mut commands,
            &mut log_state,
            log_files.as_deref(),
            success_message,
            failure_message,
        );
        return;
    }

    let result_i18n = i18n.clone();
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let operation_result = match action {
            DataCleanupAction::Logs => return Ok(CommandQueue::default()),
            DataCleanupAction::Item(DataItemKind::Music) => ivk.cleanup_catalog(lianyin_share::structs::invoke::CleanupCatalogInvoke { library_id, limit: 500 }).await.map(|result| {
                tracing::info!(?result, "歌曲资料清理完成");
                let mut args = FluentArgs::new(); args.set("deleted", result.deleted);
                success_message = result_i18n.t_args("settings-data-catalog-result", &args);
            }),
            DataCleanupAction::Item(kind @ (DataItemKind::AudioCache | DataItemKind::MainLibraryAudio)) => {
                let result = if kind == DataItemKind::MainLibraryAudio { ivk.clear_main_library_audio().await } else { ivk.clear_audio_cache().await };
                result.map(|result| {
                tracing::info!(?result, "音频缓存清理完成");
                let mut args = FluentArgs::new(); args.set("files",result.deleted_files); args.set("bytes",format_file_size(result.deleted_bytes)); args.set("failed",result.failed);
                let key = if result.failed > 0 { "settings-data-audio-result-partial" } else if result.busy > 0 || result.changed > 0 { "settings-data-audio-result-busy" } else { "settings-data-audio-result" };
                success_message = result_i18n.t_args(key, &args);
            })
            },
            DataCleanupAction::Item(kind) => match kind.db_table_kind() {
                Some(table_kind) => ivk
                    .clear_db_table(ClearDbTableInvoke { table_kind })
                    .await
                    .map(|_| ()),
                None => ivk.clear_cover_cache().await.map(|_| ()),
            },
            DataCleanupAction::FactoryReset(mode) => ivk.factory_reset(FactoryResetInvoke { mode }).await,
        };

        let mut cq = CommandQueue::default();
        match operation_result {
            Ok(()) => {
                let new_stats = if matches!(action, DataCleanupAction::Item(_)) {
                    match ivk.get_db_stats().await {
                        Ok(stats) => Some(stats),
                        Err(error) => {
                            tracing::warn!(?action, error = %error, "Data cleanup succeeded but statistics refresh failed");
                            None
                        }
                    }
                } else {
                    None
                };
                cq.push(move |world: &mut World| {
                    let Some(page) = page.filter(|page| world.get::<DataTabRoot>(*page).is_some()) else {return;};
                    if let Some(stats) = new_stats {
                        refresh_data_tab(world, page, stats);
                    }
                    world
                        .commands()
                        .trigger(ShowToast::success(success_message).duration_ms(5000));
                });
            }
            Err(error) => {
                tracing::warn!(?action, error = %error, "Data cleanup request failed");
                cq.push(move |world: &mut World| {
                    world
                        .commands()
                        .trigger(ShowToast::warning(failure_message).duration_ms(5000));
                });
            }
        }
        Ok(cq)
    }));
}

// ─── 辅助函数 ───────────────────────────────────────────────────────────────

/// A retained category is mounted only once. A visit to the cache page may
/// have moved files into the library without remounting this tab.
pub(super) fn refresh_retained(world: &mut World, owner: Entity) {
    let Some(page) = world
        .get::<Children>(owner)
        .and_then(|children| children.iter().find(|&child| world.get::<DataTabRoot>(child).is_some()))
    else {
        return;
    };
    let Some(mut root) = world.get_mut::<DataTabRoot>(page) else {
        return;
    };
    root.0 += 1;
    let revision = root.0;
    world.commands().trigger(AsyncTask::spawn(async move |ivk| {
        let stats = ivk.get_db_stats().await?;
        let mut commands = CommandQueue::default();
        commands.push(move |world: &mut World| {
            if world.get::<DataTabRoot>(page).is_some_and(|tab| tab.0 == revision) {
                refresh_data_tab(world, page, stats);
            }
        });
        Ok(commands)
    }));
}

fn retention(stats: &DbStats) -> LibraryRetention {
    LibraryRetention {
        selected: Some(stats.audio_retention),
        main_shared: stats.main_shared,
        ..default()
    }
}

fn refresh_data_tab(world: &mut World, page: Entity, stats: DbStats) {
    let Some(mut root) = world.get_mut::<DataTabRoot>(page) else {
        return;
    };
    root.0 += 1;
    for (label, DataCountText(kind)) in super::settings_controls(world, page) {
        let value = kind.quantity(&stats, world.resource::<crate::i18n::I18n>());
        if let Some(mut text) = world.get_mut::<Text>(label) {
            text.set_if_neq(Text::new(value));
        }
    }
    for (entity, control) in super::settings_controls::<DataSwitch>(world, page) {
        apply_switch_snapshot(world, entity, control.checked(&stats));
    }
    for (entity, _) in super::settings_controls::<update_policy::UpdatePolicySelect>(world, page) {
        apply_select_snapshot(world, entity, update_policy::value(stats.catalog_update_policy));
    }
    crate::ui::widget::audio_retention::sync(world, None, retention(&stats));
    if let Some(mut libraries) = world.get_mut::<CatalogCleanupLibraries>(page) {
        libraries.0 = stats.cleanup_libraries;
    }
}

#[cfg(test)]
mod tests {
    use super::{DataCleanupAction, DataCleanupNoticeKind, DataItemKind, FactoryResetMode};

    #[test]
    fn cleanup_actions_use_scope_specific_confirmation_copy() {
        let cases = [
            (
                DataCleanupAction::Item(DataItemKind::Music),
                "settings-data-confirm-metadata",
            ),
            (
                DataCleanupAction::Item(DataItemKind::Library),
                "settings-data-confirm-library",
            ),
            (
                DataCleanupAction::Item(DataItemKind::MusicList),
                "settings-data-confirm-musiclists",
            ),
            (
                DataCleanupAction::Item(DataItemKind::Loudness),
                "settings-data-confirm-loudness",
            ),
            (
                DataCleanupAction::Item(DataItemKind::CoverCache),
                "settings-data-confirm-cover-cache",
            ),
            (
                DataCleanupAction::Item(DataItemKind::DeviceConfig),
                "settings-data-confirm-device-config",
            ),
            (
                DataCleanupAction::Item(DataItemKind::ZoneConfig),
                "settings-data-confirm-zone-config",
            ),
            (
                DataCleanupAction::FactoryReset(FactoryResetMode::Basic),
                "settings-data-confirm-basic-reset",
            ),
            (
                DataCleanupAction::FactoryReset(FactoryResetMode::Full),
                "settings-data-confirm-full-reset",
            ),
        ];

        for (action, expected_key) in cases {
            assert_eq!(action.confirmation_key(), expected_key);
        }
    }

    #[test]
    fn cleanup_notice_never_reports_factory_reset_as_completed() {
        assert_eq!(
            DataCleanupAction::Item(DataItemKind::Music).notice_kind(),
            DataCleanupNoticeKind::Completed
        );
        assert_eq!(
            DataCleanupAction::FactoryReset(FactoryResetMode::Basic).notice_kind(),
            DataCleanupNoticeKind::Submitted
        );
        assert_eq!(
            DataCleanupAction::FactoryReset(FactoryResetMode::Full).notice_kind(),
            DataCleanupNoticeKind::Submitted
        );
    }
}

#[derive(Component, Clone, Copy, PartialEq, Eq)]
enum DataSwitch {
    SkipLossyUpscales,
    AutomaticFetch,
    RetainReferencedCovers,
}

impl DataSwitch {
    fn checked(self, stats: &DbStats) -> bool {
        match self {
            Self::SkipLossyUpscales => stats.skip_lossy_upscales,
            Self::AutomaticFetch => stats.automatic_auxiliary_fetch,
            Self::RetainReferencedCovers => stats.retain_referenced_covers,
        }
    }

    fn row(self, i18n: &crate::i18n::I18n, stats: &DbStats) -> impl Bundle + use<> {
        let (label, description, failure) = match self {
            Self::SkipLossyUpscales => (
                "settings-skip-upscales",
                "settings-skip-upscales-desc",
                "settings-audio-retention-save-failed",
            ),
            Self::AutomaticFetch => (
                "settings-auxiliary-auto",
                "settings-auxiliary-auto-desc",
                "settings-general-display-save-failed",
            ),
            Self::RetainReferencedCovers => (
                "settings-auxiliary-retain",
                "settings-auxiliary-retain-desc",
                "settings-general-display-save-failed",
            ),
        };
        super::settings_row_with_initial_switch(
            i18n.t(label),
            i18n.t(description),
            self.checked(stats),
            (
                self,
                save_switch_on_change(failure, move |ivk, enabled| async move {
                    if self == Self::SkipLossyUpscales {
                        return ivk
                            .set_skip_lossy_upscales(SetSkipLossyUpscalesInvoke { enabled })
                            .await;
                    }
                    let automatic = self == Self::AutomaticFetch;
                    let saved = ivk
                        .set_auxiliary_preference(SetAuxiliaryPreferenceInvoke {
                            automatic_fetch: automatic.then_some(enabled),
                            retain_referenced_covers: (!automatic).then_some(enabled),
                        })
                        .await?;
                    Ok(if automatic {
                        saved.automatic_auxiliary_fetch
                    } else {
                        saved.retain_referenced_covers
                    })
                }),
            ),
        )
    }
}

#[cfg(test)]
mod resource_retention_ui_tests {
    use super::*;
    use crate::{invoke_sender::InvokeSender, plugin::svg_icon::Icons};
    use bevy::{
        ui::{Checked, InteractionDisabled},
        ui_widgets::ValueChange,
    };
    use lianyin_share::structs::invoke::{AudioCacheStats, CleanupCatalogReturn, Ivk};
    #[derive(Resource, Default)]
    struct Tasks(Vec<AsyncTask>);
    #[derive(Resource, Default)]
    struct Notices(Vec<String>);
    fn stats(count: u64) -> DbStats {
        DbStats {
            music_count: count,
            library_count: 0,
            music_list_count: 0,
            device_config_count: 0,
            zone_config_count: 0,
            loudness_count: 0,
            cover_cache_size_bytes: 0,
            audio_cache: AudioCacheStats::default(),
            main_library_audio: AudioCacheStats::default(),
            main_shared: false,
            audio_retention: Default::default(),
            skip_lossy_upscales: true,
            automatic_auxiliary_fetch: false,
            retain_referenced_covers: true,
            catalog_update_policy: Default::default(),
            cleanup_libraries: vec![],
        }
    }
    fn app() -> (App, Entity) {
        app_with_policy(Default::default())
    }
    fn app_with_policy(policy: lianyin_share::structs::settings::CatalogUpdatePolicy) -> (App, Entity) {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default(), bevy_resvg::prelude::SvgPlugin));
        app.init_resource::<Assets<Image>>()
            .init_resource::<Tasks>()
            .init_resource::<Notices>()
            .init_resource::<logs::LogActionState>();
        app.add_observer(|mut ev: On<AsyncTask>, mut tasks: ResMut<Tasks>| {
            if let Some(task) = ev.0.take() {
                tasks.0.push(AsyncTask(Some(task)));
            }
        });
        app.add_observer(|ev: On<ShowToast>, mut notices: ResMut<Notices>| {
            notices.0.push(ev.message.clone());
        });
        app.add_observer(on_confirm_data_cleanup);
        let i18n = crate::i18n::build_i18n("en");
        app.insert_resource(i18n.clone());
        let icons = Icons::new(app.world().resource::<AssetServer>().clone());
        let initial = DbStats {
            catalog_update_policy: policy,
            ..stats(9)
        };
        let root = app.world_mut().spawn(data_tab_content(initial, icons, i18n)).id();
        app.world_mut().flush();
        // All initial values are in the same snapshot; no per-control reads.
        assert!(app.world().resource::<Tasks>().0.is_empty());
        (app, root)
    }
    #[tokio::test]
    async fn cli_release_update_policy_select_installs_backend_result_and_keeps_confirmed_value_on_failure() {
        // T2: mount the real page and run SelectChanged -> Invoke -> CQ. A
        // direct state test would miss loading the saved policy and event wiring.
        use lianyin_share::structs::settings::CatalogUpdatePolicy;
        use ui_widget::{Select, SelectChanged, SelectOptions};
        let (mut app, root) = app_with_policy(CatalogUpdatePolicy::KeepLocal);
        let select = app
            .world_mut()
            .query::<(Entity, &SelectOptions)>()
            .iter(app.world())
            .find(|(_, options)| options.0.iter().any(|option| option.value == "accept_source"))
            .map(|(entity, _)| entity)
            .expect("default update policy must be available on the data page");
        assert_eq!(
            app.world().get::<Select>(select).unwrap().selected.as_deref(),
            Some("keep_local")
        );
        for success in [true, false] {
            app.world_mut().trigger(SelectChanged {
                source: select,
                value: "accept_source".into(),
            });
            app.world_mut().flush();
            assert!(app.world().get::<InteractionDisabled>(select).is_some());
            app.world_mut().trigger(SelectChanged {
                source: select,
                value: "ask".into(),
            });
            app.world_mut().flush();
            assert_eq!(
                app.world().resource::<Tasks>().0.len(),
                1,
                "pending save must not dispatch again"
            );
            let mut task = app.world_mut().resource_mut::<Tasks>().0.pop().unwrap();
            let (ivk_tx, mut rx) = tokio::sync::mpsc::channel(1);
            let run = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx }));
            let Ivk::SetCatalogUpdatePolicy(reply, request) = rx.recv().await.unwrap() else {
                panic!("expected the narrow policy setter")
            };
            assert_eq!(request.policy, CatalogUpdatePolicy::AcceptSource);
            reply
                .send(if success {
                    Ok(CatalogUpdatePolicy::Ask)
                } else {
                    Err(anyhow::anyhow!("synthetic write failure"))
                })
                .unwrap();
            run.await.unwrap().unwrap().apply(app.world_mut());
            assert_eq!(
                app.world().get::<Select>(select).unwrap().selected.as_deref(),
                Some("ask")
            );
            assert!(app.world().get::<InteractionDisabled>(select).is_none());
        }
        app.world_mut().trigger(SelectChanged {
            source: select,
            value: "accept_source".into(),
        });
        app.world_mut().flush();
        let mut task = app.world_mut().resource_mut::<Tasks>().0.pop().unwrap();
        let (ivk_tx, mut rx) = tokio::sync::mpsc::channel(1);
        let run = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx }));
        let Ivk::SetCatalogUpdatePolicy(reply, _) = rx.recv().await.unwrap() else {
            panic!("policy setter")
        };
        app.world_mut().entity_mut(root).despawn();
        reply.send(Ok(CatalogUpdatePolicy::AcceptSource)).unwrap();
        run.await.unwrap().unwrap().apply(app.world_mut());
        assert!(app.world().get_entity(select).is_err());
    }

    #[tokio::test]
    async fn cache_management_data_page_opens_audio_storage_and_installs_committed_policy() {
        // T2: mounted row, actual ValueChange observer, generated InvokeSender,
        // and CQ installation. A direct finish() test would miss the wiring.
        let (mut app, root) = app();
        let storage = app
            .world_mut()
            .query::<(&ChildOf, &DataCountText)>()
            .iter(app.world())
            .find(|(_, count)| count.0 == DataItemKind::AudioCache)
            .unwrap()
            .0
            .parent();
        use crate::router_setup::{PageArgs, PageLink, R_SETTINGS_DATA, page_location};
        assert_eq!(
            app.world().get::<PageLink>(storage).and_then(PageLink::location),
            Some(&page_location(R_SETTINGS_DATA, PageArgs::from([("view", "cache")]))),
            "open the audio cache from its reported size"
        );
        use ui_widget::{Select, SelectChanged, SelectOptions};
        let switch = app
            .world_mut()
            .query::<(Entity, &SelectOptions)>()
            .iter(app.world())
            .find(|(_, choices)| choices.0.iter().any(|c| c.value == "direct"))
            .unwrap()
            .0;
        let filter = app
            .world_mut()
            .query::<(Entity, &DataSwitch)>()
            .iter(app.world())
            .find_map(|(entity, setting)| (*setting == DataSwitch::SkipLossyUpscales).then_some(entity))
            .unwrap();
        assert!(app.world().get::<Checked>(filter).is_some());
        assert_eq!(
            app.world().get::<Select>(switch).unwrap().selected.as_deref(),
            Some("cache")
        );
        app.world_mut().trigger(SelectChanged {
            source: switch,
            value: "save".into(),
        });
        app.world_mut().flush();
        let mut task = app.world_mut().resource_mut::<Tasks>().0.remove(0);
        let (ivk_tx, mut rx) = tokio::sync::mpsc::channel(1);
        let run = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx }));
        let Ivk::SetAudioRetention(reply, request) = rx.recv().await.unwrap() else {
            panic!("expected retention setter")
        };
        assert_eq!(
            request.retention,
            lianyin_share::structs::settings::AudioRetention::Save
        );
        reply
            .send(Ok(lianyin_share::structs::library::LibraryRetention {
                inherited: request.retention,
                main_shared: true,
                ..default()
            }))
            .unwrap();
        run.await.unwrap().unwrap().apply(app.world_mut());
        app.world_mut().flush();
        assert_eq!(
            app.world().get::<Select>(switch).unwrap().selected.as_deref(),
            Some("save")
        );
        assert!(app.world().get::<InteractionDisabled>(switch).is_none());
        app.world_mut().entity_mut(filter).trigger(|source| ValueChange {
            source,
            value: false,
            is_final: true,
        });
        app.world_mut().flush();
        let mut task = app.world_mut().resource_mut::<Tasks>().0.remove(0);
        let (ivk_tx, mut rx) = tokio::sync::mpsc::channel(1);
        let run = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx }));
        let Ivk::SetSkipLossyUpscales(reply, request) = rx.recv().await.unwrap() else {
            panic!("expected upscale filter setter")
        };
        assert!(!request.enabled);
        app.world_mut().despawn(root);
        reply.send(Ok(false)).unwrap();
        run.await.unwrap().unwrap().apply(app.world_mut());
        assert!(app.world().get_entity(switch).is_err());
    }
    #[tokio::test]
    async fn main_library_cleanup_dispatches_separately_and_refreshes_existing_page() {
        let (mut app, root) = app();
        let fetch = app
            .world_mut()
            .query::<(Entity, &DataSwitch)>()
            .iter(app.world())
            .find_map(|(id, setting)| (*setting == DataSwitch::AutomaticFetch).then_some(id))
            .unwrap();
        let policy = app
            .world_mut()
            .query_filtered::<Entity, With<update_policy::UpdatePolicySelect>>()
            .single(app.world())
            .unwrap();
        app.world_mut().trigger(ConfirmDataCleanup {
            action: DataCleanupAction::Item(DataItemKind::MainLibraryAudio),
            library_id: None,
        });
        app.world_mut().flush();
        let mut task = app.world_mut().resource_mut::<Tasks>().0.remove(0);
        let (ivk_tx, mut rx) = tokio::sync::mpsc::channel(1);
        let run = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx }));
        let Ivk::ClearMainLibraryAudio(reply) = rx.recv().await.unwrap() else {
            panic!("expected main library file cleanup")
        };
        reply
            .send(Ok(lianyin_share::structs::invoke::ClearAudioCacheReturn {
                deleted_files: 2,
                deleted_bytes: 1024,
                ..Default::default()
            }))
            .unwrap();
        let Ivk::GetDbStats(reply) = rx.recv().await.unwrap() else {
            panic!("expected stats refresh")
        };
        reply
            .send(Ok(DbStats {
                automatic_auxiliary_fetch: true,
                catalog_update_policy: lianyin_share::structs::settings::CatalogUpdatePolicy::KeepLocal,
                ..stats(9)
            }))
            .unwrap();
        run.await.unwrap().unwrap().apply(app.world_mut());
        app.world_mut().flush();
        assert!(app.world().get::<Checked>(fetch).is_some());
        assert_eq!(
            app.world()
                .get::<ui_widget::Select>(policy)
                .unwrap()
                .selected
                .as_deref(),
            Some("keep_local")
        );
        assert!(app.world().get::<DataTabRoot>(root).is_some());
        assert!(
            app.world()
                .resource::<Notices>()
                .0
                .iter()
                .any(|text| text.contains('2'))
        );
    }
    #[tokio::test]
    async fn catalog_cleanup_data_page_dispatches_bounded_request_and_displays_actual_result() {
        // T2: the mounted data action consumes the real cleanup DTO and then
        // installs authoritative statistics; the response seam is the Invoke channel.
        let (mut app, _) = app();
        app.world_mut().trigger(ConfirmDataCleanup {
            action: DataCleanupAction::Item(DataItemKind::Music),
            library_id: Some("chosen-library".into()),
        });
        app.world_mut().flush();
        let mut task = app.world_mut().resource_mut::<Tasks>().0.remove(0);
        let (ivk_tx, mut rx) = tokio::sync::mpsc::channel(1);
        let run = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx }));
        let Ivk::CleanupCatalog(reply, request) = rx.recv().await.unwrap() else {
            panic!("ordinary cleanup must not clear a table")
        };
        assert_eq!(request.library_id.as_deref(), Some("chosen-library"));
        assert_eq!(request.limit, 500);
        reply
            .send(Ok(CleanupCatalogReturn {
                deleted: 3,
                skipped: 0,
                has_more: false,
            }))
            .unwrap();
        let Ivk::GetDbStats(reply) = rx.recv().await.unwrap() else {
            panic!("refresh current stats")
        };
        reply.send(Ok(stats(6))).unwrap();
        run.await.unwrap().unwrap().apply(app.world_mut());
        app.world_mut().flush();
        assert!(
            app.world()
                .resource::<Notices>()
                .0
                .iter()
                .any(|text| text.contains('3') && !text.contains("Repeat"))
        );
        let (_, count) = app
            .world_mut()
            .query::<(&DataCountText, &Text)>()
            .iter(app.world())
            .find(|(kind, _)| kind.0 == DataItemKind::Music)
            .unwrap();
        assert!(count.0.contains('6'));
    }
}
