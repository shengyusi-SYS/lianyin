//! Only the translation slots change when the reader switches languages.
mod control;
pub(in crate::ui::view::player) use control::TranslationControl;

use super::{LyricLine, LyricsDocumentBody, PlayerLyricsQueries, PlayerLyricsState, set_lyrics_scroll_y};
use crate::{i18n::I18n, ui::view::player::preferences::Preferences};
use bevy::prelude::*;
use icu_locale::{Locale, LocaleCanonicalizer};
use lianyin_share::structs::{
    lyrics::{LyricRole, automatic_translation},
    settings::LyricTranslation,
};
use std::borrow::Cow;

#[derive(Component)]
pub(super) struct Slot(pub(super) usize);

#[derive(Debug, Clone, Default)]
pub(super) struct Selection {
    applied: Option<LyricTranslation>,
    anchor: Option<(Entity, f32)>,
}

// Resolve the saved tag once per selection, outside the line and paint loops.
// Canonical aliases (en / eng) match without discarding script or region.
fn translation_tag<'a>(tags: &'a [String], saved: &str) -> Option<&'a str> {
    fn canonical(tag: &str) -> Option<Locale> {
        let mut locale = tag.parse().ok()?;
        LocaleCanonicalizer::new_common().canonicalize(&mut locale);
        Some(locale)
    }

    tags.iter()
        .find(|tag| tag.eq_ignore_ascii_case(saved))
        .or_else(|| {
            let saved = canonical(saved)?;
            tags.iter().find(|tag| canonical(tag).as_ref() == Some(&saved))
        })
        .map(String::as_str)
}

pub(super) fn has_variant(line: &LyricLine) -> bool {
    line.variants.iter().any(|v| v.role == LyricRole::Translation)
}

fn read<'a>(line: &'a LyricLine, language: Option<&str>) -> Option<Cow<'a, str>> {
    let tag = language?;
    // Linked segments are in source order. Keep one slot even when a translation
    // track has more lines than the lead, preserving each segment's line break.
    let mut parts = line
        .variants
        .iter()
        .filter(|v| v.role == LyricRole::Translation && v.language.eq_ignore_ascii_case(tag))
        .map(|v| v.text.as_str())
        .filter(|s| !s.is_empty());
    let mut text = Cow::Borrowed(parts.next()?);
    for part in parts {
        let combined = text.to_mut();
        combined.push('\n');
        combined.push_str(part);
    }
    Some(text)
}

fn row_top(world: &World, entity: Entity) -> Option<f32> {
    Some(world.get::<UiGlobalTransform>(entity)?.translation.y - world.get::<ComputedNode>(entity)?.size().y * 0.5)
}

fn visible_anchor(
    world: &World,
    queries: &mut PlayerLyricsQueries,
    state: &PlayerLyricsState,
) -> Option<(Entity, f32)> {
    let (_, Some(node), Some(transform), _) = queries.viewports.iter(world).next()? else {
        return None;
    };
    let top = transform.translation.y - node.size().y * 0.5;
    let bottom = top + node.size().y;
    state.ui_mount.lines.iter().find_map(|row| {
        let y = row_top(world, row.line)?;
        (y < bottom && y + world.get::<ComputedNode>(row.line)?.size().y > top).then_some((row.line, y))
    })
}

fn restore_anchor(world: &mut World, queries: &mut PlayerLyricsQueries, anchor: (Entity, f32)) {
    let Some((viewport, Some(node), _, Some(scroll))) = queries.viewports.iter(world).next() else {
        return;
    };
    let Some(y) = row_top(world, anchor.0) else { return };
    let max = (node.content_size().y - node.size().y).max(0.0) * node.inverse_scale_factor();
    let target = scroll.0.y + (y - anchor.1) * node.inverse_scale_factor();
    set_lyrics_scroll_y(world, viewport, scroll.0, target.clamp(0.0, max));
}

pub(super) fn apply(world: &mut World, queries: &mut PlayerLyricsQueries, rebuilt: bool) -> bool {
    if rebuilt {
        control::mount(world, queries);
    }
    let state = world.resource::<PlayerLyricsState>();
    if state.document.as_ref().is_none_or(|d| d.languages.is_empty()) {
        return false;
    }
    if state.ui_mount.translation.anchor.is_some()
        && let Some(anchor) = world
            .resource_mut::<PlayerLyricsState>()
            .ui_mount
            .translation
            .anchor
            .take()
    {
        restore_anchor(world, queries, anchor);
    }
    let preference = world
        .get_resource::<Preferences>()
        .map_or(LyricTranslation::Auto, |p| p.value.lyric_translation);
    let state = world.resource::<PlayerLyricsState>();
    if state.ui_mount.translation.applied == Some(preference) {
        return false;
    }
    let anchor = (!rebuilt && !state.interaction.follow_enabled)
        .then(|| visible_anchor(world, queries, state))
        .flatten();
    world.resource_scope(|world, mut state: Mut<PlayerLyricsState>| {
        let Some(document) = state.document.as_ref() else {
            return false;
        };
        let LyricsDocumentBody::Synced(blocks) = &document.body else {
            return false;
        };
        let language = match &preference {
            LyricTranslation::Auto => {
                let choices = document.languages.iter().map(String::as_str).collect::<Vec<_>>();
                automatic_translation(&choices, &world.resource::<I18n>().locale())
            }
            LyricTranslation::Language(tag) => translation_tag(&document.languages, tag.as_str()),
            LyricTranslation::Off => None,
        };
        control::update(world, queries, preference, language);
        let mut changed = false;
        for (row, block) in state.ui_mount.lines.iter().zip(blocks) {
            for &entity in &row.translations {
                let Some(&Slot(index)) = world.get::<Slot>(entity) else {
                    continue;
                };
                let translated = read(&block.lines[index], language);
                let wrapper = world.get::<ChildOf>(entity).unwrap().parent();
                let display = if translated.is_some() {
                    Display::Flex
                } else {
                    Display::None
                };
                if let Some(mut node) = world.get_mut::<Node>(wrapper)
                    && node.display != display
                {
                    node.display = display;
                    changed = true;
                }
                if let Some(value) = translated
                    && let Some(mut text) = world.get_mut::<Text>(entity)
                    && text.0 != value
                {
                    text.0 = value.into_owned();
                    changed = true;
                }
            }
        }
        state.ui_mount.translation = Selection {
            applied: Some(preference),
            anchor: anchor.filter(|_| changed),
        };
        changed
    })
}
