//! 表单和搜索共用 Bevy 编辑器。文本内容交给 EditableText，皮肤和焦点反馈交给 Flair。

use bevy::{
    app::{App, Plugin, Update},
    ecs::{
        bundle::Bundle,
        component::Component,
        event::EntityEvent,
        hierarchy::{ChildOf, Children},
        observer::On,
        query::{Changed, With},
        relationship::RelatedSpawner,
        spawn::{SpawnRelated, SpawnWith},
        system::{Commands, Query},
    },
    input::{
        ButtonState,
        keyboard::{KeyCode, KeyboardInput},
    },
    input_focus::{FocusCause, FocusedInput, InputFocus, tab_navigation::TabIndex},
    picking::Pickable,
    prelude::{DetectChangesMut, Entity, Name, Text, TextColor, Visibility, World, default},
    text::{
        EditableText, EditableTextFilter, FontSize, Justify, LineBreak, LineHeight, TextCursorStyle, TextEdit,
        TextEditChange, TextLayout,
    },
    ui::{AlignItems, BorderRadius, Node, Overflow, PositionType, UiRect, Val},
};
use bevy_flair::prelude::ClassList;

use crate::font_styles::ui_text_font;
#[cfg(target_os = "android")]
use bevy::ecs::schedule::IntoScheduleConfigs;

/// 已提交的编辑值。程序写入此组件时也会同步到原生编辑器。
#[derive(Component, Clone, Debug, Default)]
pub struct TextInputValue(pub String);

/// 编辑器提交了不同的文本。处理时可以读取已同步的 TextInputValue。
/// 光标、选区、预编辑和直接赋值都不会发起表单操作。
#[derive(EntityEvent)]
pub struct TextInputEdited {
    pub entity: Entity,
}

/// 同一次挂载即具备键盘导航、原生编辑和光标，无需等下一帧补组件。
#[derive(Component, Clone, Copy, Default)]
#[require(bevy::ui_widgets::TextInput, TabIndex(0), TextCursorStyle)]
pub struct TextInputContainer;

#[derive(Clone)]
pub struct TextInputProps {
    pub placeholder: String,
    pub initial_value: String,
    pub max_characters: Option<usize>,
    /// 多行框保留三行可见内容，超出后由原生编辑器滚动。
    pub multiline: bool,
    pub filter: Option<EditableTextFilter>,
    pub masked: bool,
    pub width: Val,
    pub min_width: Val,
}

impl Default for TextInputProps {
    fn default() -> Self {
        Self {
            placeholder: String::new(),
            initial_value: String::new(),
            max_characters: None,
            multiline: false,
            filter: None,
            masked: false,
            width: Val::Percent(100.0),
            min_width: Val::ZERO,
        }
    }
}

#[derive(Component)]
struct TextInputPlaceholderLabel;

pub fn dialog_input(props: TextInputProps) -> impl Bundle {
    let class = if props.multiline {
        "ly-standard-dialog-input is-multiline"
    } else {
        "ly-standard-dialog-input"
    };
    (ClassList::new(class), editor(props, |_| {}))
}

pub(crate) fn search_field(props: TextInputProps, icon: bevy_resvg::prelude::UiSvg) -> impl Bundle {
    (
        ClassList::new("ly-search-field"),
        editor(props, move |parent| {
            parent.spawn((
                Name::new("SearchFieldIcon"),
                icon,
                Node::default(),
                TextColor::default(),
                ClassList::new("ly-search-icon"),
                Pickable::IGNORE,
            ));
        }),
    )
}

pub(crate) fn search_input(label: String, props: TextInputProps) -> impl bevy::scene::Scene {
    use bevy::{a11y::AccessibilityNode, picking::hover::Hovered, prelude::bsn};

    let mut accessibility = accesskit::Node::new(accesskit::Role::TextInput);
    accessibility.set_label(label);
    let (editor, value, filter) = editable_text(TextInputProps {
        multiline: false,
        ..props
    });
    bsn! {
        TextInputContainer editor value filter
        Node::default() Hovered::default() ClassList::new("search")
        AccessibilityNode(accessibility)
    }
}

fn editable_text(props: TextInputProps) -> (EditableText, TextInputValue, EditableTextFilter) {
    let editor = EditableText {
        cursor_width: 0.3,
        max_characters: props.max_characters,
        visible_lines: Some(if props.multiline { 3.0 } else { 1.0 }),
        allow_newlines: props.multiline,
        mask: props.masked.then_some('•'),
        ..EditableText::new(&props.initial_value)
    };
    (
        editor,
        TextInputValue(props.initial_value),
        props.filter.unwrap_or_default(),
    )
}

fn editor(
    mut props: TextInputProps,
    adornment: impl FnOnce(&mut RelatedSpawner<ChildOf>) + Send + Sync + 'static,
) -> impl Bundle {
    let multiline = props.multiline;
    let linebreak = if multiline {
        LineBreak::WordOrCharacter
    } else {
        LineBreak::NoWrap
    };
    let placeholder = std::mem::take(&mut props.placeholder);
    let empty = props.initial_value.is_empty();
    let font = || ui_text_font(FontSize::Px(14.0));
    let line_height = LineHeight::RelativeToFont(1.4);
    (
        Name::new(if multiline { "TextArea" } else { "TextInput" }),
        TextInputContainer,
        TextLayout::new(Justify::Left, linebreak),
        font(),
        line_height,
        TextColor::default(),
        Node {
            align_items: if multiline {
                AlignItems::FlexStart
            } else {
                AlignItems::Center
            },
            padding: UiRect::horizontal(Val::Px(12.0)),
            border_radius: BorderRadius::all(Val::Px(8.0)),
            overflow: Overflow::clip(),
            width: props.width,
            min_width: props.min_width,
            ..default()
        },
        editable_text(props),
        Children::spawn(SpawnWith(move |parent: &mut RelatedSpawner<ChildOf>| {
            if !placeholder.is_empty() {
                parent.spawn((
                    Name::new("TextInputPlaceholder"),
                    TextInputPlaceholderLabel,
                    if empty {
                        Visibility::Inherited
                    } else {
                        Visibility::Hidden
                    },
                    Pickable::IGNORE,
                    Text::new(placeholder),
                    font(),
                    line_height,
                    TextLayout::new(Justify::Left, linebreak),
                    ClassList::new("ly-editor-placeholder"),
                    Node {
                        position_type: PositionType::Absolute,
                        left: Val::Px(12.0),
                        right: Val::Px(12.0),
                        ..default()
                    },
                ));
            }
            adornment(parent);
        })),
    )
}

fn sync_text_input_value_from_editable(
    edit: On<TextEditChange>,
    mut commands: Commands,
    mut inputs: Query<(&EditableText, &mut TextInputValue, Option<&Children>), With<TextInputContainer>>,
    mut placeholders: Query<&mut Visibility, With<TextInputPlaceholderLabel>>,
) {
    let Ok((editor, mut value, children)) = inputs.get_mut(edit.event_target()) else {
        return;
    };
    // 光标和选区移动也会产生 TextEditChange，不为相同内容分配字符串。
    let current = editor.value();
    if value.0 != current {
        current.as_ref().clone_into(&mut value.0);
        commands.trigger(TextInputEdited {
            entity: edit.event_target(),
        });
    }
    // IME 预编辑尚未提交，必须按编辑器实际显示的内容判断占位。
    if let Some(children) = children {
        for &child in children {
            if let Ok(mut visibility) = placeholders.get_mut(child) {
                visibility.set_if_neq(if editor.editor().raw_text().is_empty() {
                    Visibility::Inherited
                } else {
                    Visibility::Hidden
                });
            }
        }
    }
}

#[derive(Component)]
struct ClearButton(Entity);

/// Empty an editor without leaving a queued edit to restore the previous query.
pub fn clear_text_input(world: &mut World, editor: Entity) {
    if let Some(mut input) = world.get_mut::<EditableText>(editor)
        && !input.pending_edits.is_empty()
    {
        input.pending_edits.clear();
    }
    if let Some(mut value) = world.get_mut::<TextInputValue>(editor)
        && !value.0.is_empty()
    {
        value.0.clear();
    }
}

/// Bind one editor and its adjacent clear action. Layout stays with the caller.
pub fn bind_clear_button(world: &mut World, editor: Entity, button: Entity) {
    let visible = world
        .get::<TextInputValue>(editor)
        .is_some_and(|value| !value.0.is_empty());
    crate::focus::set_flex(world, button, visible, editor);
    world.entity_mut(editor).insert(ClearButton(button));
    world
        .entity_mut(button)
        .observe(move |_: On<crate::TapActivate>, mut commands: Commands| {
            commands.queue(move |world: &mut World| {
                clear_text_input(world, editor);
                if world.get::<TextInputContainer>(editor).is_some()
                    && let Some(mut focus) = world.get_resource_mut::<InputFocus>()
                {
                    focus.set(editor, FocusCause::Pressed);
                }
            });
        });
}

fn sync_editable_from_text_input_value(
    mut inputs: Query<
        (Entity, &TextInputValue, &mut EditableText, Option<&ClearButton>),
        (With<TextInputContainer>, Changed<TextInputValue>),
    >,
    buttons: Query<&Node>,
    mut commands: Commands,
) {
    for (editor, value, mut editable, clear) in &mut inputs {
        if let Some(&ClearButton(button)) = clear
            && let Ok(node) = buttons.get(button)
        {
            crate::focus::sync_flex(&mut commands, button, node, !value.0.is_empty(), editor);
        }
        if editable.value() == value.0 {
            continue;
        }
        if editable.mask.is_some() {
            editable.clear();
            if !value.0.is_empty() {
                editable.queue_edit(TextEdit::Insert(value.0.as_str().into()));
            }
        } else {
            editable.editor_mut().set_text(&value.0);
            editable.queue_edit(TextEdit::TextEnd(false));
        }
    }
}

fn should_consume_enter(key_code: KeyCode, state: ButtonState, multiline: bool, composing: bool) -> bool {
    state == ButtonState::Pressed
        && matches!(key_code, KeyCode::Enter | KeyCode::NumpadEnter)
        && !multiline
        && !composing
}

fn consume_single_line_enter(
    mut ev: On<FocusedInput<KeyboardInput>>,
    inputs: Query<&EditableText, With<TextInputContainer>>,
) {
    let Ok(editable) = inputs.get(ev.focused_entity) else {
        return;
    };

    if should_consume_enter(
        ev.input.key_code,
        ev.input.state,
        editable.allow_newlines,
        editable.is_composing(),
    ) {
        ev.propagate(false);
    }
}

#[cfg(any(target_os = "android", test))]
#[path = "text_input/android.rs"]
mod android_text_sync;

/// 主题化输入框插件。
pub struct ThemeTextInputPlugin;

impl Plugin for ThemeTextInputPlugin {
    fn build(&self, app: &mut App) {
        app.add_observer(sync_text_input_value_from_editable)
            .add_observer(consume_single_line_enter)
            .add_systems(Update, sync_editable_from_text_input_value);

        #[cfg(target_os = "android")]
        {
            app.init_resource::<android_text_sync::AndroidTextState>().add_systems(
                bevy::app::PostUpdate,
                (
                    android_text_sync::begin_android_edit
                        .after(bevy::ui::UiSystems::Layout)
                        .before(bevy::text::EditableTextSystems),
                    android_text_sync::finish_android_edit
                        .after(bevy::text::EditableTextSystems)
                        .before(bevy::ui::UiSystems::PostLayout),
                ),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use bevy::{
        asset::AssetPlugin,
        input::keyboard::Key,
        input_focus::InputFocus,
        prelude::{App, Entity, MinimalPlugins, Window},
        text::TextPlugin,
    };

    use super::*;

    #[test]
    fn placeholder_tracks_the_editor_including_ime_preedit_and_programmatic_clear() {
        let (mut app, window, _) = text_input_enter_test_app(false);
        let input = app
            .world_mut()
            .spawn((
                ChildOf(window),
                dialog_input(TextInputProps {
                    placeholder: "名称".into(),
                    ..default()
                }),
            ))
            .id();
        #[derive(Component, Default)]
        struct Edits(Vec<String>);
        app.world_mut().entity_mut(input).insert(Edits::default()).observe(
            |ev: On<TextInputEdited>, mut changes: Query<(&TextInputValue, &mut Edits)>| {
                let (value, mut edits) = changes.get_mut(ev.entity).unwrap();
                edits.0.push(value.0.clone());
            },
        );
        let clear = app.world_mut().spawn((ChildOf(window), Node::default())).id();
        bind_clear_button(app.world_mut(), input, clear);
        let clear_hidden = |app: &App| {
            app.world()
                .get::<bevy::input_focus::tab_navigation::TabNavigationDisabled>(clear)
                .unwrap()
                .0
        };
        let placeholder = app.world().get::<Children>(input).unwrap()[0];
        let visibility = |app: &App| *app.world().get::<Visibility>(placeholder).unwrap();
        assert_eq!(visibility(&app), Visibility::Inherited);

        app.world_mut()
            .get_mut::<EditableText>(input)
            .unwrap()
            .queue_edit(TextEdit::ImeSetCompose {
                value: "拼".into(),
                cursor: None,
            });
        app.update();
        assert_eq!(visibility(&app), Visibility::Hidden);
        assert!(app.world().get::<TextInputValue>(input).unwrap().0.is_empty());
        assert!(clear_hidden(&app));

        app.world_mut()
            .get_mut::<EditableText>(input)
            .unwrap()
            .queue_edit(TextEdit::ImeCommit { value: "拼音".into() });
        app.update();
        assert_eq!(app.world().get::<TextInputValue>(input).unwrap().0, "拼音");
        app.world_mut()
            .get_mut::<EditableText>(input)
            .unwrap()
            .queue_edit(TextEdit::TextStart(false));
        app.update();
        assert!(!clear_hidden(&app));
        app.world_mut().trigger(crate::TapActivate { entity: clear });
        app.update();
        assert_eq!(app.world().resource::<InputFocus>().get(), Some(input));
        assert!(clear_hidden(&app));
        assert_eq!(visibility(&app), Visibility::Inherited);
        assert_eq!(app.world().get::<Edits>(input).unwrap().0, ["拼音"]);
    }

    #[test]
    fn text_input_enter_single_line_press_is_consumed() {
        assert!(should_consume_enter(KeyCode::Enter, ButtonState::Pressed, false, false,));
        assert!(should_consume_enter(
            KeyCode::NumpadEnter,
            ButtonState::Pressed,
            false,
            false,
        ));
    }

    #[test]
    fn text_input_enter_multiline_composing_release_and_other_keys_are_not_consumed() {
        assert!(!should_consume_enter(KeyCode::Enter, ButtonState::Pressed, true, false,));
        assert!(!should_consume_enter(KeyCode::Enter, ButtonState::Pressed, false, true,));
        assert!(!should_consume_enter(
            KeyCode::Enter,
            ButtonState::Released,
            false,
            false,
        ));
        assert!(!should_consume_enter(
            KeyCode::Space,
            ButtonState::Pressed,
            false,
            false,
        ));
    }

    #[derive(bevy::prelude::Resource, Default)]
    struct PropagatedInputCount(usize);

    fn count_propagated_input(
        _event: On<FocusedInput<KeyboardInput>>,
        mut count: bevy::prelude::ResMut<PropagatedInputCount>,
    ) {
        count.0 += 1;
    }

    fn keyboard_input(key_code: KeyCode, state: ButtonState, window: Entity) -> KeyboardInput {
        KeyboardInput {
            key_code,
            logical_key: Key::Enter,
            state,
            text: None,
            repeat: false,
            window,
        }
    }

    fn text_input_enter_test_app(multiline: bool) -> (App, Entity, Entity) {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default(), TextPlugin))
            .add_plugins((
                bevy::input::InputPlugin,
                bevy::input_focus::InputFocusPlugin,
                bevy::input_focus::InputDispatchPlugin,
            ))
            .add_plugins(ThemeTextInputPlugin)
            .init_resource::<PropagatedInputCount>();

        let window = app
            .world_mut()
            .spawn((Window::default(), bevy::window::PrimaryWindow))
            .observe(count_propagated_input)
            .id();
        let input = app
            .world_mut()
            .spawn((
                TextInputContainer,
                EditableText {
                    allow_newlines: multiline,
                    ..EditableText::new("")
                },
            ))
            .id();
        app.world_mut().entity_mut(window).add_child(input);
        app.world_mut().insert_resource(InputFocus::from_entity(input));
        (app, window, input)
    }

    fn apply_android_snapshot(app: &mut App, input: Entity, text: &str, anchor: usize, focus: usize) -> bool {
        use android_text_sync::{Selection, TextSnapshot};
        use bevy::{
            prelude::Mut,
            text::{FontCx, LayoutCx},
        };

        let snapshot = TextSnapshot {
            text: text.into(),
            selection: Selection { anchor, focus },
        };
        let previous = snapshot.queue(&mut app.world_mut().get_mut::<EditableText>(input).unwrap());
        app.update();
        app.world_mut().resource_scope(|world, mut fonts: Mut<FontCx>| {
            world.resource_scope(|world, mut layout: Mut<LayoutCx>| {
                snapshot.settle(
                    &mut world.get_mut::<EditableText>(input).unwrap(),
                    previous,
                    &mut fonts,
                    &mut layout,
                )
            })
        })
    }

    #[test]
    fn password_input_preserves_value_and_native_selection_while_masking_the_editor() {
        use android_text_sync::{Selection, TextSnapshot};

        let (mut app, window, _) = text_input_enter_test_app(false);
        let input = app
            .world_mut()
            .spawn((
                ChildOf(window),
                dialog_input(TextInputProps {
                    masked: true,
                    initial_value: "a中😀b".into(),
                    ..default()
                }),
            ))
            .id();
        app.update();

        assert!(apply_android_snapshot(&mut app, input, "a中😀b", 4, 1));
        let editable = app.world().get::<EditableText>(input).unwrap();
        assert_eq!(editable.editor().raw_text(), "••••");
        assert_eq!(
            TextSnapshot::from_editor(editable),
            TextSnapshot {
                text: "a中😀b".into(),
                selection: Selection { anchor: 4, focus: 1 },
            }
        );

        app.world_mut()
            .get_mut::<EditableText>(input)
            .unwrap()
            .queue_edit(TextEdit::Insert("x".into()));
        app.update();
        assert_eq!(app.world().get::<TextInputValue>(input).unwrap().0, "axb");
        let editable = app.world().get::<EditableText>(input).unwrap();
        assert_eq!(editable.editor().raw_text(), "•••");

        app.world_mut().get_mut::<TextInputValue>(input).unwrap().0.clear();
        app.update();
        let editable = app.world().get::<EditableText>(input).unwrap();
        assert!(editable.value().is_empty());
        assert!(editable.editor().raw_text().is_empty());
    }

    // Use the actual keyboard/IME handlers to exercise the TextInput marker.
    #[test]
    fn constructed_text_input_accepts_keyboard_and_chinese_ime() {
        let mut app = App::new();
        app.add_plugins((
            MinimalPlugins,
            AssetPlugin::default(),
            bevy::scene::ScenePlugin,
            TextPlugin,
            bevy::input::InputPlugin,
            bevy::input_focus::InputFocusPlugin,
            bevy::input_focus::InputDispatchPlugin,
        ))
        .add_message::<bevy::window::Ime>()
        .add_message::<bevy::picking::events::PointerRelease>()
        .init_resource::<bevy::ui::UiScale>()
        .init_resource::<bevy::picking::events::PointerState>()
        .add_plugins((bevy::ui_widgets::TextInputPlugin, ThemeTextInputPlugin));
        let window = app
            .world_mut()
            .spawn((Window::default(), bevy::window::PrimaryWindow))
            .id();
        let input = app
            .world_mut()
            .spawn(dialog_input(TextInputProps {
                placeholder: "Search".into(),
                ..default()
            }))
            .id();
        let inputs = [input].into_iter();
        let inputs = {
            use bevy::scene::WorldSceneExt;
            let search = app
                .world_mut()
                .spawn_scene(crate::design_system::search_input(
                    "Search".into(),
                    TextInputProps::default(),
                ))
                .unwrap()
                .id();
            inputs.chain([search])
        };
        for input in inputs {
            app.world_mut().entity_mut(window).add_child(input);
            app.world_mut()
                .resource_mut::<InputFocus>()
                .set(input, bevy::input_focus::FocusCause::Pressed);
            let mut key = keyboard_input(KeyCode::KeyA, ButtonState::Pressed, window);
            key.logical_key = Key::Character("a".into());
            key.text = Some("a".into());
            app.world_mut().write_message(key);
            app.update();
            app.update();
            assert_eq!(app.world().get::<EditableText>(input).unwrap().editor().text(), "a");
            app.world_mut().write_message(bevy::window::Ime::Commit {
                window,
                value: "中文升级验证".into(),
            });
            app.update();
            app.update();
            assert_eq!(
                app.world().get::<EditableText>(input).unwrap().editor().text(),
                "a中文升级验证"
            );
            if let Some(value) = app.world().get::<TextInputValue>(input) {
                assert_eq!(value.0, "a中文升级验证");
            }
            // The same editor used by both constructors receives full Android snapshots.
            assert!(apply_android_snapshot(&mut app, input, "abcd", 4, 4));
            let mut editable = app.world_mut().get_mut::<EditableText>(input).unwrap();
            editable.queue_edit(TextEdit::Left(false));
            editable.queue_edit(TextEdit::Left(false));
            app.update();
            let projected =
                android_text_sync::TextSnapshot::from_editor(app.world().get::<EditableText>(input).unwrap());
            assert_eq!(
                projected.selection,
                android_text_sync::Selection { anchor: 2, focus: 2 }
            );

            assert!(apply_android_snapshot(&mut app, input, "abXcd", 3, 3));
            let editor = app.world().get::<EditableText>(input).unwrap().editor();
            assert_eq!(editor.text(), "abXcd");
            assert_eq!(
                editor.raw_selection().focus().index(),
                3,
                "an Android edit in the middle must keep the caret after the inserted character"
            );

            assert!(apply_android_snapshot(&mut app, input, "abXcd", 4, 1));
            let editor = app.world().get::<EditableText>(input).unwrap().editor();
            assert_eq!(editor.selected_text(), Some("bXc"));
            assert_eq!(editor.raw_selection().focus().index(), 1);

            // The legacy field limit still rejects a replacement and keeps the last accepted selection.
            app.world_mut().get_mut::<EditableText>(input).unwrap().max_characters = Some(3);
            assert!(apply_android_snapshot(&mut app, input, "中ab", 2, 2));
            assert!(!apply_android_snapshot(&mut app, input, "中abc", 4, 4));
            let editor = app.world().get::<EditableText>(input).unwrap().editor();
            assert_eq!(editor.text(), "中ab", "native snapshots must retain editor limits");
            assert_eq!(editor.raw_selection().focus().index(), 4);
            if let Some(value) = app.world().get::<TextInputValue>(input) {
                assert_eq!(value.0, "中ab");
            }
            assert!(apply_android_snapshot(&mut app, input, "", 0, 0));
            assert_eq!(app.world().get::<EditableText>(input).unwrap().editor().text(), "");
            assert!(app.world().get::<Window>(window).unwrap().ime_enabled);
            assert!(
                app.world().get::<TextCursorStyle>(input).is_some(),
                "editable input must supply the native cursor renderer"
            );
        }
    }

    #[test]
    fn text_input_enter_observer_consumes_single_line_and_retains_focus() {
        let (mut app, window, input) = text_input_enter_test_app(false);
        app.world_mut()
            .write_message(keyboard_input(KeyCode::Enter, ButtonState::Pressed, window));
        app.update();

        assert_eq!(app.world().resource::<InputFocus>().get(), Some(input));
        assert_eq!(app.world().resource::<PropagatedInputCount>().0, 0);
    }

    #[test]
    fn text_input_enter_observer_leaves_multiline_input_unconsumed() {
        let (mut app, window, _) = text_input_enter_test_app(true);
        app.world_mut()
            .write_message(keyboard_input(KeyCode::Enter, ButtonState::Pressed, window));
        app.update();

        assert_eq!(app.world().resource::<PropagatedInputCount>().0, 1);
    }

    #[test]
    fn text_input_enter_observer_leaves_composing_single_line_input_unconsumed() {
        let (mut app, window, input) = text_input_enter_test_app(false);
        app.world_mut()
            .get_mut::<EditableText>(input)
            .unwrap()
            .queue_edit(TextEdit::ImeSetCompose {
                value: "拼".into(),
                cursor: None,
            });
        app.update();
        assert!(app.world().get::<EditableText>(input).unwrap().is_composing());

        app.world_mut()
            .write_message(keyboard_input(KeyCode::Enter, ButtonState::Pressed, window));
        app.update();

        assert_eq!(app.world().resource::<InputFocus>().get(), Some(input));
        assert_eq!(app.world().resource::<PropagatedInputCount>().0, 1);
    }

    #[test]
    fn text_input_enter_observer_consumes_single_line_numpad_enter_and_retains_focus() {
        let (mut app, window, input) = text_input_enter_test_app(false);
        app.world_mut()
            .write_message(keyboard_input(KeyCode::NumpadEnter, ButtonState::Pressed, window));
        app.update();

        assert_eq!(app.world().resource::<InputFocus>().get(), Some(input));
        assert_eq!(app.world().resource::<PropagatedInputCount>().0, 0);
    }
}
