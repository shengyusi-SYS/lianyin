//! 网络弹窗共用的原位状态栏。

use bevy::{ecs::spawn::SpawnWith, prelude::*};
use ui_widget::{ThemeBackgroundColor, ThemeTextColor, ThemedText, theme::ThemeToken, tokens};

use crate::i18n::I18n;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StatusKind {
    Success,
    Info,
    Warning,
    Error,
}

fn status_text_token(kind: &StatusKind) -> ThemeToken {
    match kind {
        StatusKind::Success => tokens::COLOR_SUCCESS,
        StatusKind::Info => tokens::ACCENT,
        StatusKind::Warning => tokens::COLOR_WARNING,
        StatusKind::Error => tokens::COLOR_DANGER,
    }
}

pub(super) fn show_connecting_status(commands: &mut Commands, entity: Entity, message: &'static str) {
    commands.queue(move |world: &mut World| {
        let text = world.resource::<I18n>().t(message);
        show_result_status(world, entity, StatusKind::Info, &text, "", "");
    });
}

pub(super) fn show_result_status(
    world: &mut World,
    status: Entity,
    kind: StatusKind,
    title: &str,
    device_name: &str,
    hint: &str,
) {
    let text_token = status_text_token(&kind);
    let lines = [title, device_name, hint].map(str::to_owned);
    let Ok(mut builder) = world.get_entity_mut(status) else {
        return;
    };
    builder.despawn_children().with_child((
        Name::new("add-device-status"),
        Node {
            min_width: Val::ZERO,
            flex_direction: FlexDirection::Column,
            row_gap: Val::Px(4.0),
            padding: UiRect::axes(Val::Px(16.0), Val::Px(14.0)),
            border_radius: BorderRadius::all(Val::Px(12.0)),
            ..default()
        },
        ThemeBackgroundColor(if kind == StatusKind::Error {
            tokens::COLOR_DANGER_DIM
        } else {
            tokens::BG_SECONDARY
        }),
        Children::spawn(SpawnWith(move |s: &mut ChildSpawner| {
            for (line, color) in lines
                .into_iter()
                .zip([text_token, tokens::TEXT_PRIMARY, tokens::TEXT_MUTED])
                .filter(|(line, _)| !line.is_empty())
            {
                s.spawn((
                    Text::new(line),
                    ThemedText,
                    TextLayout::linebreak(bevy::text::LineBreak::WordOrCharacter),
                    ui_widget::ui_text_font(13.0),
                    bevy::text::LineHeight::Px(20.0),
                    ThemeTextColor(color),
                ));
            }
        })),
    ));
}
