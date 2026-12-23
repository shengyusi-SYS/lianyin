use super::{EditableText, FontCx, LayoutCx, NativeBuffer, NativeChange, NativeSnapshot, Selection, TextSnapshot};
use bevy::{
    android::{
        ANDROID_APP,
        android_activity::input::{TextInputState, TextSpan},
    },
    input_focus::InputFocus,
    prelude::*,
    text::TextReadWriteMode,
    ui::InteractionDisabled,
    ui_widgets::TextInput,
    window::RequestRedraw,
};

impl From<TextInputState> for NativeSnapshot {
    fn from(native: TextInputState) -> Self {
        let selection = |span: TextSpan| Selection {
            anchor: span.start,
            focus: span.end,
        };
        Self {
            edit: TextSnapshot {
                text: native.text,
                selection: selection(native.selection),
            },
            compose: native.compose_region.map(selection),
        }
    }
}

impl From<NativeSnapshot> for TextInputState {
    fn from(snapshot: NativeSnapshot) -> Self {
        let span = |selection: Selection| TextSpan {
            start: selection.anchor,
            end: selection.focus,
        };
        Self {
            text: snapshot.edit.text,
            selection: span(snapshot.edit.selection),
            compose_region: snapshot.compose.map(span),
        }
    }
}

#[derive(Resource, Default)]
pub(in crate::controls::text_input) struct AndroidTextState(Option<FocusedEditor>);

struct FocusedEditor {
    entity: Entity,
    native: NativeBuffer,
    displayed: Option<NativeSnapshot>,
    incoming: Option<Selection>,
}

type Editors<'w, 's> = Query<
    'w,
    's,
    (&'static mut EditableText, &'static TextReadWriteMode),
    (With<TextInput>, Without<InteractionDisabled>),
>;

pub(in crate::controls::text_input) fn begin_android_edit(
    focus: Res<InputFocus>,
    mut state: ResMut<AndroidTextState>,
    mut editors: Editors,
) {
    let Some(app) = ANDROID_APP.get() else { return };
    let Some((entity, mut editor)) = focus.get().and_then(|entity| {
        let (editor, mode) = editors.get_mut(entity).ok()?;
        (*mode == TextReadWriteMode::Editable).then_some((entity, editor))
    }) else {
        state.0 = None;
        return;
    };

    let native = NativeSnapshot::from(app.text_input_state());
    let Some(session) = state.0.as_mut().filter(|session| session.entity == entity) else {
        state.0 = Some(FocusedEditor {
            entity,
            native: NativeBuffer::new(native),
            displayed: None,
            incoming: None,
        });
        return;
    };

    match session.native.observe(native) {
        NativeChange::Edit => session.incoming = Some(session.native.observed.edit.queue(&mut editor)),
        NativeChange::Composition => {
            if let Some(displayed) = &mut session.displayed
                && displayed.edit == session.native.observed.edit
            {
                displayed.compose = session.native.observed.compose;
            }
        }
        NativeChange::Echo | NativeChange::Unchanged => {}
    }
}

pub(in crate::controls::text_input) fn finish_android_edit(
    focus: Res<InputFocus>,
    mut state: ResMut<AndroidTextState>,
    mut editors: Editors,
    mut fonts: ResMut<FontCx>,
    mut layout: ResMut<LayoutCx>,
    mut redraw: MessageWriter<RequestRedraw>,
) {
    let Some(app) = ANDROID_APP.get() else { return };
    let Some(session) = state.0.as_mut().filter(|session| focus.get() == Some(session.entity)) else {
        return;
    };
    let Ok((mut editor, mode)) = editors.get_mut(session.entity) else {
        return;
    };
    if *mode != TextReadWriteMode::Editable {
        return;
    }

    let mut rejected = false;
    if let Some(previous) = session.incoming.take() {
        if session
            .native
            .observed
            .edit
            .settle(&mut editor, previous, &mut fonts, &mut layout)
        {
            // Acknowledging accepted IME input by writing the same buffer would
            // restart InputConnection and interrupt composition.
            session.displayed = Some(NativeSnapshot {
                edit: TextSnapshot::from_editor(&editor),
                compose: session.native.observed.compose,
            });
            redraw.write(RequestRedraw);
            return;
        }
        rejected = true;
    }

    let stable = session
        .displayed
        .as_ref()
        .filter(|last| !rejected && last.edit.matches_editor(&editor));
    if stable.is_some_and(|last| session.native.is_current_or_pending(last)) {
        return;
    }

    if session.displayed.is_some() && NativeSnapshot::from(app.text_input_state()) != session.native.observed {
        // Let the next edit pass consume the newer platform input first.
        redraw.write(RequestRedraw);
        return;
    }

    let desired = stable.cloned().unwrap_or_else(|| {
        let edit = TextSnapshot::from_editor(&editor);
        let compose = session.displayed.as_ref().and_then(|last| {
            last.compose.filter(|region| {
                let within = |offset| (region.anchor..=region.focus).contains(&offset);
                !rejected
                    && last.edit.text == edit.text
                    && within(edit.selection.anchor)
                    && within(edit.selection.focus)
            })
        });
        NativeSnapshot { edit, compose }
    });
    session.displayed = Some(desired.clone());
    if session.native.needs_write(&desired) {
        app.set_text_input_state(desired.clone().into());
        session.native.sent = Some(desired);
        redraw.write(RequestRedraw);
    }
}
