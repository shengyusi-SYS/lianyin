//! Keep the player title, lyric preview and reading view on the same automatic
//! serif stack. An explicit lyric choice applies only to the original text.
use bevy::{prelude::*, text::FontSource};
use lianyin_share::structs::settings::LyricFont;

use super::{PlayerLyricsState, sync_player_lyrics_page};
use crate::{
    plugin::font_manager::{ActiveUiFont, FontRegistry},
    ui::view::player::preferences::Preferences,
};

#[derive(Component, Clone, Copy, Default, PartialEq, Eq)]
pub(in crate::ui::view::player) enum Typeface {
    #[default]
    Title,
    Lyrics,
}

pub(crate) fn install(app: &mut App) {
    app.add_observer(apply_on_insert)
        .add_systems(Update, refresh.before(sync_player_lyrics_page));
}

pub(crate) fn effective_font<'a>(choice: &'a LyricFont, registry: &FontRegistry) -> &'a LyricFont {
    match choice {
        LyricFont::Family(family) if registry.system_families().binary_search(family).is_err() => &LyricFont::Auto,
        _ => choice,
    }
}

pub(crate) fn font_source(choice: &LyricFont, ui: &ActiveUiFont) -> FontSource {
    match choice {
        LyricFont::Auto => {
            FontSource::families(r#""Noto Serif CJK SC", "Songti SC", "Source Han Serif SC", "Times New Roman", serif"#)
        }
        LyricFont::Interface => FontSource::Handle(ui.handle.clone()),
        LyricFont::Family(family) => FontSource::family(family.as_str()),
    }
}

fn apply_on_insert(
    event: On<Add<Typeface>>,
    mut texts: Query<(&Typeface, &mut TextFont)>,
    preferences: Res<Preferences>,
    registry: Res<FontRegistry>,
    ui: Res<ActiveUiFont>,
) {
    let Ok((role, mut text)) = texts.get_mut(event.entity) else {
        return;
    };
    let choice = match role {
        Typeface::Title => &LyricFont::Auto,
        Typeface::Lyrics => effective_font(&preferences.lyric_font, &registry),
    };
    text.font = font_source(choice, &ui);
}

fn refresh(
    preferences: Res<Preferences>,
    ui: Res<ActiveUiFont>,
    registry: Res<FontRegistry>,
    mut previous: Local<LyricFont>,
    mut state: ResMut<PlayerLyricsState>,
    mut texts: Query<(&Typeface, &mut TextFont)>,
) {
    if !preferences.is_changed() && !ui.is_changed() {
        return;
    }
    let choice = effective_font(&preferences.lyric_font, &registry);
    if *previous == *choice && !(ui.is_changed() && *choice == LyricFont::Interface) {
        return;
    }
    previous.clone_from(choice);
    let source = font_source(choice, &ui);
    for (role, mut text) in &mut texts {
        if *role == Typeface::Lyrics && text.font != source {
            text.font.clone_from(&source);
        }
    }
    // Re-measure and follow after layout, without discarding the document or cursor.
    if state.layout.is_some() {
        state.layout = None;
    }
}
