//! 启动期资源缺失时的最小错误态视图。
//!
//! 文案首选 `I18n::t`（该资源对 fallback locale 的 `common.ftl` 已内嵌兜底，
//! 缺失时返回 key，由 `fetch()` 再回落到硬编码英文）；
//! 再挂一套独立 FluentBundle 属于重复防御，已刻意避免。

use crate::i18n::I18n;
use crate::runtime_assets::FatalAssetError;
use bevy::prelude::*;

fn fetch(i18n: Option<&I18n>, key: &str, fallback: &str) -> String {
    match i18n {
        Some(i) => {
            let s = i.t(key);
            if s == key { fallback.to_string() } else { s }
        }
        None => fallback.to_string(),
    }
}

/// 由 UiPlugin 在检测到 `FatalAssetError` 后挂载 Startup system。
pub fn install(app: &mut App) {
    app.add_systems(Startup, setup_fatal_error_view);
}

fn setup_fatal_error_view(mut commands: Commands, fatal: Res<FatalAssetError>, i18n: Option<Res<I18n>>) {
    let i18n_ref = i18n.as_deref();
    let title = fetch(i18n_ref, "fatal-assets-title", "Critical assets missing");
    let detail = fetch(
        i18n_ref,
        "fatal-assets-detail",
        "涟音 cannot start because required resources were not found. \
         Please reinstall or run `bun run ly test desktop` to rebuild the asset bundle.",
    );
    let missing_preview = fatal.missing.iter().take(10).cloned().collect::<Vec<_>>().join("\n");
    commands.spawn((
        Name::new("fatal_assets_root"),
        (
            Node {
                width: Val::Percent(100.0),
                height: Val::Percent(100.0),
                flex_direction: FlexDirection::Column,
                align_items: AlignItems::Center,
                justify_content: JustifyContent::Center,
                padding: UiRect::all(Val::Px(32.0)),
                row_gap: Val::Px(16.0),
                column_gap: Val::Px(16.0),
                ..default()
            },
            BackgroundColor(bevy::color::Color::BLACK),
        ),
        children![
            (
                TextFont {
                    font_size: bevy::text::FontSize::Px(24.0),
                    ..default()
                },
                TextColor(Color::srgb(1.0, 0.4, 0.4)),
                Text::new(title)
            ),
            (
                TextFont {
                    font_size: bevy::text::FontSize::Px(14.0),
                    ..default()
                },
                TextColor(Color::WHITE),
                Text::new(detail)
            ),
            (
                TextFont {
                    font_size: bevy::text::FontSize::Px(12.0),
                    ..default()
                },
                TextColor(Color::srgb(0.7, 0.7, 0.7)),
                Text::new(missing_preview),
            ),
        ],
    ));
}
