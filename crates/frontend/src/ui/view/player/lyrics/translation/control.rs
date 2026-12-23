//! The header offers one toggle or a language menu, both bound to the displayed lyrics.
use super::{I18n, LyricTranslation, PlayerLyricsQueries, PlayerLyricsState, Preferences};
use crate::{
    plugin::svg_icon::ResSvgIcons,
    ui::view::player::{lyrics::LyricsDocumentRevision, preferences},
};
use bevy::{a11y::AccessibilityNode, prelude::*, ui::Checked};
use ui_widget::{
    Select, SelectChanged, SelectOption, SelectOptions, TapActivate,
    design_system::{self as ds, ButtonKind},
};

#[derive(Component, Clone, Default)]
#[require(Node)]
pub(in crate::ui::view::player) struct TranslationControl;

fn label(tag: &str, i18n: &I18n) -> String {
    let key = match tag.to_ascii_lowercase().as_str() {
        "zh" | "zho" | "chi" => "zh",
        "zh-hans" | "zh-cn" => "hans",
        "zh-hant" | "zh-tw" => "hant",
        "en" | "eng" => "en",
        "ja" | "jpn" => "ja",
        "ko" | "kor" => "ko",
        "und" => "und",
        _ => return tag.to_owned(),
    };
    i18n.t(&format!("player-translation-{key}"))
}

fn commit(revision: LyricsDocumentRevision, next: LyricTranslation, mut commands: Commands) {
    commands.queue(move |world: &mut World| {
        let state = world.resource::<PlayerLyricsState>();
        if state.document.as_ref().is_none_or(|d| d.revision != revision) {
            return;
        }
        let mut preferences = world.resource_mut::<Preferences>();
        if preferences.value.lyric_translation != next {
            preferences.value.lyric_translation = next;
            preferences::save(world);
        }
    });
}

fn choose(revision: LyricsDocumentRevision, event: On<SelectChanged>, commands: Commands) {
    let next = match event.value.as_str() {
        "auto" => LyricTranslation::Auto,
        "off" => LyricTranslation::Off,
        value => {
            let Ok(tag) = value.parse() else { return };
            LyricTranslation::Language(tag)
        }
    };
    commit(revision, next, commands);
}

// Rebuild the trigger only with its document. Its popup and options are children
// of that trigger, so a song change also retires an open menu.
pub(super) fn mount(world: &mut World, queries: &mut PlayerLyricsQueries) {
    let Ok(slot) = queries.translation_controls.single(world) else {
        return;
    };
    if world.get::<Children>(slot).is_some() {
        if let Some((viewport, ..)) = queries.viewports.iter(world).next() {
            ui_widget::focus::leave_subtree(world, slot, viewport);
        }
        world.entity_mut(slot).despawn_children();
    }
    let state = world.resource::<PlayerLyricsState>();
    let Some(document) = state.document.as_ref().filter(|d| !d.languages.is_empty()) else {
        world.get_mut::<Node>(slot).unwrap().display = Display::None;
        return;
    };
    let revision = document.revision;
    let i18n = world.resource::<I18n>();
    let options = (document.languages.len() > 1).then(|| {
        let mut items = vec![SelectOption::new("auto", i18n.t("player-translation-auto"))];
        items.extend(
            document
                .languages
                .iter()
                .map(|tag| SelectOption::new(tag, label(tag, i18n))),
        );
        items.push(SelectOption::new("off", i18n.t("player-translation-off")));
        SelectOptions(items)
    });
    let (button, hover, tab, mut classes, mut accessible) =
        ds::icon_button_root(i18n.t("player-translation"), ButtonKind::Ghost);
    classes.add("player-lyrics-action");
    if options.is_some() {
        accessible.set_has_popup(accesskit::HasPopup::Menu);
    }
    let icon = world.resource::<ResSvgIcons>().icons.languages();
    world.get_mut::<Node>(slot).unwrap().display = Display::Flex;
    let mut button = world.spawn((
        button,
        hover,
        tab,
        classes,
        accessible,
        Name::new("player-translation-choice"),
        ChildOf(slot),
        children![ds::button_icon(icon)],
    ));
    if let Some(options) = options {
        button
            .insert(options)
            .observe(move |event: On<SelectChanged>, commands: Commands| choose(revision, event, commands));
    } else {
        button.observe(
            move |event: On<TapActivate>, checked: Query<(), With<Checked>>, commands: Commands| {
                let next = if checked.contains(event.entity) {
                    LyricTranslation::Off
                } else {
                    LyricTranslation::Auto
                };
                commit(revision, next, commands);
            },
        );
    }
}

pub(super) fn update(
    world: &mut World,
    queries: &mut PlayerLyricsQueries,
    choice: LyricTranslation,
    language: Option<&str>,
) {
    let Some(&button) = queries
        .translation_controls
        .single(world)
        .ok()
        .and_then(|slot| world.get::<Children>(slot)?.first())
    else {
        return;
    };
    let mut button = world.entity_mut(button);
    if button.contains::<SelectOptions>() {
        let selected = match choice {
            LyricTranslation::Auto => "auto",
            _ => language.unwrap_or("off"),
        };
        button.insert(Select {
            selected: Some(selected.to_owned()),
        });
        return;
    }
    let toggled = if language.is_some() {
        button.insert(Checked);
        accesskit::Toggled::True
    } else {
        button.remove::<Checked>();
        accesskit::Toggled::False
    };
    if let Some(mut node) = button.get_mut::<AccessibilityNode>() {
        node.set_toggled(toggled);
    }
}

#[test]
fn switching_lyrics_retires_the_open_menu_and_single_translation_toggles_in_place() {
    use crate::ui::view::player::{lyrics::tests::timed_lyrics_world, tests::player_layout_test_base_app};
    use bevy::{
        input_focus::{InputFocus, InputFocusVisible},
        ui_widgets::{Activate, MenuPopup},
    };

    let mut app = player_layout_test_base_app();
    app.add_plugins(ui_widget::SelectPlugin)
        .init_resource::<InputFocus>()
        .init_resource::<InputFocusVisible>()
        .init_resource::<Preferences>()
        .insert_resource(timed_lyrics_world().remove_resource::<PlayerLyricsState>().unwrap());
    let world = app.world_mut();
    world.resource_mut::<PlayerLyricsState>().ui_mount = default();
    let row = world.spawn((TranslationControl, Node::default())).id();
    let mut queries = PlayerLyricsQueries::from_world(world);
    super::apply(world, &mut queries, true);
    let picker = world.get::<Children>(row).unwrap()[0];
    world.trigger(Activate { entity: picker });
    world.flush();
    let menu = world.query_filtered::<Entity, With<MenuPopup>>().single(world).unwrap();
    world.resource_mut::<PlayerLyricsState>().clear_remote_display();
    // A pending choice from the departing song must not replace the preference.
    world.trigger(SelectChanged {
        source: picker,
        value: "en".into(),
    });
    world.flush();
    super::apply(world, &mut queries, true);
    assert!(world.get_entity(menu).is_err());
    assert_eq!(world.get::<Node>(row).unwrap().display, Display::None);
    assert_eq!(
        world.resource::<Preferences>().value.lyric_translation,
        LyricTranslation::Auto
    );

    let mut state = timed_lyrics_world().remove_resource::<PlayerLyricsState>().unwrap();
    state.ui_mount = default();
    state.document.as_mut().unwrap().languages.retain(|tag| tag == "en");
    world.insert_resource(state);
    super::apply(world, &mut queries, true);
    let toggle = world.get::<Children>(row).unwrap()[0];
    for expected in [LyricTranslation::Off, LyricTranslation::Auto] {
        world.trigger(TapActivate { entity: toggle });
        world.flush();
        super::apply(world, &mut queries, false);
        assert_eq!(world.resource::<Preferences>().value.lyric_translation, expected);
        assert_eq!(
            world.get::<Checked>(toggle).is_some(),
            expected == LyricTranslation::Auto
        );
    }
}
