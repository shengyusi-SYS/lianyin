//! GameTextInput owns the soft keyboard buffer. Bevy owns the editable field.
use std::borrow::Cow;

use super::{EditableText, TextEdit};
use bevy::{
    math::Vec2,
    text::{FontCx, LayoutCx, TextLineYBounds, cursor_reveal_rect},
};

#[cfg(target_os = "android")]
#[path = "android/platform.rs"]
mod platform;
#[cfg(target_os = "android")]
pub(super) use platform::{AndroidTextState, begin_android_edit, finish_android_edit};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Selection {
    pub(super) anchor: usize,
    pub(super) focus: usize,
}

impl Selection {
    fn from_editor(editable: &EditableText) -> Self {
        let editor = editable.editor();
        let text = editor.raw_text();
        let selection = editor.raw_selection();
        let value = editor_value(editable);
        let utf16_offset = |index| {
            let prefix = &text[..text.floor_char_boundary(index)];
            if editable.mask.is_some() {
                // Bevy displays one glyph per Unicode scalar in the real value.
                value.chars().take(prefix.chars().count()).map(char::len_utf16).sum()
            } else {
                prefix.encode_utf16().count()
            }
        };
        Self {
            anchor: utf16_offset(selection.anchor().index()),
            focus: utf16_offset(selection.focus().index()),
        }
    }

    fn apply(self, editable: &mut EditableText, fonts: &mut FontCx, layout: &mut LayoutCx) {
        if self == Self::from_editor(editable) {
            return;
        }
        let text = editable.editor.raw_text();
        let (anchor, focus) = if editable.mask.is_some() {
            let value = editable.value();
            let masked_offset = |offset| {
                let index = value[..byte_offset(&value, offset)].chars().count();
                text.char_indices().nth(index).map_or(text.len(), |(byte, _)| byte)
            };
            (masked_offset(self.anchor), masked_offset(self.focus))
        } else {
            (byte_offset(text, self.anchor), byte_offset(text, self.focus))
        };
        let mut driver = editable.editor.driver(fonts, &mut layout.0);
        driver.select_byte_range(anchor, focus);
        if let Some(cursor) = cursor_reveal_rect(&mut driver) {
            let layout = driver.layout();
            editable.viewport.reveal_caret(
                cursor,
                Vec2::new(layout.full_width(), layout.height()),
                editable.cursor_margin,
                layout.lines().map(|line| TextLineYBounds::from_line(&line)),
            );
        }
    }
}

fn editor_value(editable: &EditableText) -> Cow<'_, str> {
    if editable.mask.is_some() {
        editable.value()
    } else {
        // GameTextInput also owns the active composition for unmasked fields.
        Cow::Borrowed(editable.editor().raw_text())
    }
}

/// GameTextInput uses UTF-16 offsets. Parley uses UTF-8 byte offsets.
fn byte_offset(text: &str, mut offset: usize) -> usize {
    for (byte, character) in text.char_indices() {
        if offset < character.len_utf16() {
            return byte;
        }
        offset -= character.len_utf16();
    }
    text.len()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct TextSnapshot {
    pub(super) text: String,
    pub(super) selection: Selection,
}

impl TextSnapshot {
    pub(super) fn from_editor(editable: &EditableText) -> Self {
        Self {
            text: editor_value(editable).into_owned(),
            selection: Selection::from_editor(editable),
        }
    }

    #[cfg(target_os = "android")]
    fn matches_editor(&self, editable: &EditableText) -> bool {
        self.text == editor_value(editable) && self.selection == Selection::from_editor(editable)
    }

    pub(super) fn queue(&self, editable: &mut EditableText) -> Selection {
        let previous = Selection::from_editor(editable);
        if editor_value(editable) != self.text {
            editable.queue_edit(TextEdit::SelectAll);
            editable.queue_edit(if self.text.is_empty() {
                TextEdit::Backspace
            } else {
                TextEdit::Insert(self.text.as_str().into())
            });
        }
        previous
    }

    pub(super) fn settle(
        &self,
        editable: &mut EditableText,
        previous: Selection,
        fonts: &mut FontCx,
        layout: &mut LayoutCx,
    ) -> bool {
        let accepted = editor_value(editable) == self.text;
        let selection = if accepted { self.selection } else { previous };
        selection.apply(editable, fonts, layout);
        accepted
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct NativeSnapshot {
    edit: TextSnapshot,
    compose: Option<Selection>,
}

struct NativeBuffer {
    observed: NativeSnapshot,
    sent: Option<NativeSnapshot>,
}

#[derive(Debug, PartialEq, Eq)]
enum NativeChange {
    Unchanged,
    Echo,
    Edit,
    Composition,
}

impl NativeBuffer {
    fn new(observed: NativeSnapshot) -> Self {
        Self { observed, sent: None }
    }

    fn observe(&mut self, snapshot: NativeSnapshot) -> NativeChange {
        // Keyboard updates can arrive before the queued app write reaches Java.
        let change = if self.sent.as_ref() == Some(&snapshot) {
            self.sent = None;
            NativeChange::Echo
        } else if snapshot == self.observed {
            return NativeChange::Unchanged;
        } else if snapshot.edit != self.observed.edit {
            NativeChange::Edit
        } else {
            NativeChange::Composition
        };
        self.observed = snapshot;
        change
    }

    fn needs_write(&self, desired: &NativeSnapshot) -> bool {
        self.sent.as_ref().unwrap_or(&self.observed) != desired
    }

    fn is_current_or_pending(&self, desired: &NativeSnapshot) -> bool {
        self.observed == *desired || self.sent.as_ref() == Some(desired)
    }
}

#[cfg(test)]
mod tests {
    use super::{NativeBuffer, NativeChange, NativeSnapshot, Selection, TextSnapshot, byte_offset};

    #[test]
    fn android_selection_offsets_map_to_utf8_boundaries() {
        assert_eq!(byte_offset("中😀a", 1), 3);
        assert_eq!(byte_offset("中😀a", 2), 3);
        assert_eq!(byte_offset("中😀a", 3), 7);
        assert_eq!(byte_offset("中😀a", 9), 8);
    }

    #[test]
    fn android_late_app_write_does_not_replace_new_keyboard_input() {
        let snapshot = |text: &str, caret| NativeSnapshot {
            edit: TextSnapshot {
                text: text.into(),
                selection: Selection {
                    anchor: caret,
                    focus: caret,
                },
            },
            compose: None,
        };
        let mut platform = NativeBuffer::new(snapshot("abcd", 4));
        let app_write = snapshot("abcd", 2);
        platform.sent = Some(app_write.clone());
        let keyboard_edit = snapshot("abcdX", 5);
        assert_eq!(platform.observe(keyboard_edit.clone()), NativeChange::Edit);
        assert!(platform.is_current_or_pending(&keyboard_edit));
        assert_eq!(platform.observe(app_write), NativeChange::Echo);
        assert!(!platform.is_current_or_pending(&keyboard_edit));
        assert!(platform.needs_write(&keyboard_edit));
    }
}
