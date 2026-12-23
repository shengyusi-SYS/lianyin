use bevy::{prelude::Commands, text::EditableTextFilter};
use lianyin_share::user_text::{
    DESCRIPTION_MAX_CHARACTERS, DIRECT_ADDRESS_MAX_CHARACTERS, EXTERNAL_SOURCE_URL_MAX_CHARACTERS, NAME_MAX_CHARACTERS,
    NOTE_MAX_CHARACTERS, PORT_MAX_CHARACTERS, SEARCH_MAX_CHARACTERS, is_allowed_multiline_character,
    is_allowed_single_line_character,
};

use crate::i18n::I18n;

fn single_line(max_characters: usize) -> ui_widget::TextInputProps {
    ui_widget::TextInputProps {
        max_characters: Some(max_characters),
        multiline: false,
        filter: Some(EditableTextFilter::new(is_allowed_single_line_character)),
        ..Default::default()
    }
}

fn multiline(max_characters: usize) -> ui_widget::TextInputProps {
    ui_widget::TextInputProps {
        max_characters: Some(max_characters),
        multiline: true,
        filter: Some(EditableTextFilter::new(is_allowed_multiline_character)),
        ..Default::default()
    }
}

pub fn required_name() -> ui_widget::TextInputProps {
    single_line(NAME_MAX_CHARACTERS)
}

pub fn optional_name() -> ui_widget::TextInputProps {
    single_line(NAME_MAX_CHARACTERS)
}

pub fn search() -> ui_widget::TextInputProps {
    single_line(SEARCH_MAX_CHARACTERS)
}

pub fn direct_address() -> ui_widget::TextInputProps {
    single_line(DIRECT_ADDRESS_MAX_CHARACTERS)
}

pub fn external_source_url() -> ui_widget::TextInputProps {
    single_line(EXTERNAL_SOURCE_URL_MAX_CHARACTERS)
}

fn ascii_digit(value: char) -> bool {
    value.is_ascii_digit()
}

pub fn port() -> ui_widget::TextInputProps {
    ui_widget::TextInputProps {
        max_characters: Some(PORT_MAX_CHARACTERS),
        multiline: false,
        filter: Some(EditableTextFilter::new(ascii_digit)),
        ..Default::default()
    }
}

pub fn description() -> ui_widget::TextInputProps {
    multiline(DESCRIPTION_MAX_CHARACTERS)
}

pub fn note() -> ui_widget::TextInputProps {
    multiline(NOTE_MAX_CHARACTERS)
}

pub fn show_invalid_warning(commands: &mut Commands, i18n: &I18n) {
    commands.trigger(ui_widget::ShowToast::warning(i18n.t("input-validation-invalid")).duration_ms(5000));
}

#[cfg(test)]
mod tests {
    use bevy::{
        asset::AssetPlugin,
        prelude::{App, MinimalPlugins},
        text::{EditableText, TextEdit, TextPlugin},
    };

    use super::*;

    fn assert_single_line(props: &ui_widget::TextInputProps, max: usize) {
        assert_eq!(props.max_characters, Some(max));
        assert!(!props.multiline);
        assert!(props.filter.is_some());
    }

    #[test]
    fn user_text_input_name_search_and_address_presets_are_single_line_filtered() {
        assert_single_line(&required_name(), 64);
        assert_single_line(&optional_name(), 64);
        assert_single_line(&search(), 200);
        assert_single_line(&direct_address(), 260);
        assert_single_line(&external_source_url(), 2048);
    }

    #[test]
    fn user_text_input_description_and_note_presets_are_multiline_filtered() {
        let description = description();
        assert_eq!(description.max_characters, Some(1024));
        assert!(description.multiline);
        assert!(description.filter.is_some());

        let note = note();
        assert_eq!(note.max_characters, Some(4096));
        assert!(note.multiline);
        assert!(note.filter.is_some());
    }

    #[test]
    fn user_text_input_port_preset_only_accepts_ascii_digits() {
        let port = port();
        assert_eq!(port.max_characters, Some(5));
        assert!(!port.multiline);
        assert!(port.filter.is_some());

        assert!(ascii_digit('0'));
        assert!(ascii_digit('9'));
        assert!(!ascii_digit('a'));
        assert!(!ascii_digit('\u{ff11}'));
    }

    fn value_after_filtered_insert(props: ui_widget::TextInputProps, value: &str) -> String {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default(), TextPlugin))
            .init_resource::<bevy::input_focus::InputFocus>()
            .insert_resource(ui_widget::UiTheme::default())
            .add_plugins(ui_widget::ThemeTextInputPlugin);

        let entity = app.world_mut().spawn(ui_widget::text_input_with_props(props)).id();
        app.update();
        app.world_mut()
            .get_mut::<EditableText>(entity)
            .unwrap()
            .queue_edit(TextEdit::Insert(value.into()));
        app.update();

        app.world().get::<EditableText>(entity).unwrap().value().to_string()
    }

    #[test]
    fn user_text_input_port_preset_mounts_ascii_digit_filter() {
        assert_eq!(value_after_filtered_insert(port(), "7"), "7");
        assert_eq!(value_after_filtered_insert(port(), "a"), "");
        assert_eq!(value_after_filtered_insert(port(), "１"), "");
        assert_eq!(value_after_filtered_insert(port(), "\n"), "");
    }

    #[test]
    fn user_text_input_shared_single_and_multiline_filters_are_mounted() {
        assert_eq!(value_after_filtered_insert(required_name(), "\n"), "");
        assert_eq!(value_after_filtered_insert(description(), "\n"), "\n");
        assert_eq!(value_after_filtered_insert(description(), "\u{0007}"), "");
    }
}
