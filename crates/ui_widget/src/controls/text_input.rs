//! 文本输入控件
//!
//! 基于 Bevy 0.20 `EditableText` 与 `TextInput` 的主题化包装，保留业务侧稳定语义：
//! * `TextInputValue` — 读写输入框当前值
//! * `TextInputContainer` — 标记输入框实体

use bevy::{
    app::{App, Plugin, Update},
    color::Alpha,
    ecs::{
        bundle::Bundle,
        component::Component,
        entity::Entity,
        event::EntityEvent,
        hierarchy::{ChildOf, Children},
        observer::On,
        query::{Added, Changed, Has, With},
        relationship::RelatedSpawner,
        spawn::{SpawnRelated, SpawnWith},
        system::{Commands, Query, Res},
    },
    input::{
        ButtonState,
        keyboard::{KeyCode, KeyboardInput},
    },
    input_focus::{FocusedInput, InputFocus, tab_navigation::TabIndex},
    picking::Pickable,
    prelude::{Name, Text, TextColor, Visibility, default},
    text::{
        EditableText, EditableTextFilter, FontSize, Justify, LineBreak, LineHeight, TextCursorStyle, TextEdit,
        TextEditChange, TextFont, TextLayout,
    },
    ui::{
        AlignItems, BorderColor, BorderRadius, Display, FlexDirection, InteractionDisabled, JustifyContent, Node,
        Overflow, PositionType, UiRect, Val,
    },
    ui_widgets::SelectAllOnFocus,
};

use crate::{
    font_styles::ui_text_font,
    theme::{ThemeBackgroundColor, ThemeBorderColor, ThemeTextColor, UiTheme},
    tokens,
};

#[cfg(target_os = "android")]
use bevy::ecs::schedule::IntoScheduleConfigs;

const TEXT_INPUT_BORDER_WIDTH: f32 = 1.0;
const TEXT_INPUT_LINE_HEIGHT: f32 = 1.4;
const TEXT_INPUT_MIN_CONTENT_WIDTH: f32 = 1.0;

/// 业务兼容：输入框当前值。
#[derive(Component, Clone, Debug, Default)]
pub struct TextInputValue(pub String);

/// 标记输入框容器（即真实 `EditableText` 实体）。
#[derive(Component, Clone, Copy, Default)]
pub struct TextInputContainer;

/// 输入框构建属性。
#[derive(Clone)]
pub struct TextInputProps {
    pub placeholder: String,
    pub initial_value: String,
    pub max_characters: Option<usize>,
    pub font_size: f32,
    pub multiline: bool,
    pub min_rows: Option<u32>,
    pub centered: bool,
    pub filter: Option<EditableTextFilter>,
    pub masked: bool,
    pub select_all_on_focus: bool,
    pub focusable: bool,
    pub width: Val,
    pub min_width: Val,
    pub padding_x: f32,
    pub padding_y: f32,
    pub border_radius: f32,
}

impl Default for TextInputProps {
    fn default() -> Self {
        Self {
            placeholder: String::new(),
            initial_value: String::new(),
            max_characters: None,
            font_size: 15.0,
            multiline: false,
            min_rows: None,
            centered: false,
            filter: None,
            masked: false,
            select_all_on_focus: false,
            focusable: true,
            width: Val::Percent(100.0),
            min_width: Val::Auto,
            padding_x: 12.0,
            padding_y: 10.0,
            border_radius: 8.0,
        }
    }
}

#[derive(Component)]
struct TextInputPlaceholderLabel {
    owner: Entity,
}

#[derive(Component)]
struct ShowPlaceholderWhenFocused;

#[derive(Component, Clone, Copy, Default)]
struct TextInputPropsMarker {
    multiline: bool,
}

#[derive(Component, Clone)]
struct TextInputRuntimeOptions {
    filter: Option<EditableTextFilter>,
    select_all_on_focus: bool,
    focusable: bool,
}

#[derive(Bundle)]
struct TextInputCoreBundle {
    name: Name,
    container: TextInputContainer,
    props: TextInputPropsMarker,
    runtime_options: TextInputRuntimeOptions,
    value: TextInputValue,
    editable_text: EditableText,
    input_widget: bevy::ui_widgets::TextInput,
    text_layout: TextLayout,
    text_font: TextFont,
    line_height: LineHeight,
    text_color: TextColor,
    cursor_style: TextCursorStyle,
    node: Node,
}

/// 构建单行文本输入框。
pub fn text_input(placeholder: &str) -> impl Bundle {
    text_input_with_props(TextInputProps {
        placeholder: placeholder.to_string(),
        ..default()
    })
}

/// 构建带初始值的单行文本输入框。
pub fn text_input_with_value(placeholder: &str, initial_value: &str) -> impl Bundle {
    text_input_with_props(TextInputProps {
        placeholder: placeholder.to_string(),
        initial_value: initial_value.to_string(),
        ..default()
    })
}

/// 构建多行文本域。
pub fn textarea(placeholder: &str, min_rows: u32) -> impl Bundle {
    text_input_with_props(TextInputProps {
        placeholder: placeholder.to_string(),
        multiline: true,
        min_rows: Some(min_rows),
        ..default()
    })
}

/// 构建自定义文本输入框。
pub fn text_input_with_props(props: TextInputProps) -> impl Bundle {
    (
        editor(props, ThemeTextColor(tokens::INPUT_PLACEHOLDER), |_| {}),
        ThemeTextColor(tokens::INPUT_TEXT),
        ThemeBackgroundColor(tokens::INPUT_BG),
        ThemeBorderColor(tokens::INPUT_BORDER),
    )
}

#[cfg(feature = "design-system")]
pub fn dialog_input(props: TextInputProps) -> impl Bundle {
    let class = if props.multiline {
        "ly-standard-dialog-input is-multiline"
    } else {
        "ly-standard-dialog-input"
    };
    (
        editor(
            TextInputProps {
                padding_y: if props.multiline { 10.0 } else { 0.0 },
                font_size: 14.0,
                ..props
            },
            (),
            |_| {},
        ),
        crate::design_system::DesignTextInput,
        bevy_flair::prelude::ClassList::new(class),
        ShowPlaceholderWhenFocused,
        BorderColor::default(),
    )
}

#[cfg(feature = "design-system")]
pub(crate) fn search_field(props: TextInputProps, icon: bevy_resvg::prelude::UiSvg) -> impl Bundle {
    (
        bevy_flair::prelude::ClassList::new("ly-search-field"),
        BorderColor::default(),
        ThemeTextColor(tokens::INPUT_TEXT),
        editor(
            TextInputProps {
                padding_x: 40.0,
                padding_y: 0.0,
                font_size: 14.0,
                ..props
            },
            ThemeTextColor(tokens::INPUT_PLACEHOLDER),
            move |parent| {
                parent.spawn((
                    Name::new("SearchFieldIcon"),
                    icon,
                    Node::default(),
                    bevy::prelude::TextColor::default(),
                    bevy_flair::prelude::ClassList::new("ly-search-icon"),
                    Pickable::IGNORE,
                ));
            },
        ),
    )
}

#[cfg(feature = "design-system")]
pub(crate) fn search_input(label: String, props: TextInputProps) -> impl bevy::scene::Scene {
    use bevy::{a11y::AccessibilityNode, picking::hover::Hovered, prelude::bsn};
    use bevy_flair::prelude::ClassList;

    let mut accessibility = accesskit::Node::new(accesskit::Role::TextInput);
    accessibility.set_label(label);
    let props = TextInputProps {
        multiline: false,
        ..props
    };
    let editor = editable_text(&props);
    let value = TextInputValue(props.initial_value.clone());
    let options = runtime_options(&props);
    bsn! {
        bevy::ui_widgets::TextInput editor TextInputContainer value
        TextInputPropsMarker { multiline: false } options
        crate::design_system::DesignTextInput TextCursorStyle::default()
        Node::default() Hovered::default() ClassList::new("search")
        AccessibilityNode(accessibility)
    }
}

fn runtime_options(props: &TextInputProps) -> TextInputRuntimeOptions {
    TextInputRuntimeOptions {
        filter: props.filter.clone(),
        select_all_on_focus: props.select_all_on_focus,
        focusable: props.focusable,
    }
}

fn editable_text(props: &TextInputProps) -> EditableText {
    EditableText {
        cursor_width: 0.3,
        max_characters: props.max_characters,
        visible_lines: props.min_rows.map(|rows| rows as f32).or(Some(1.0)),
        allow_newlines: props.multiline,
        mask: props.masked.then_some('•'),
        ..EditableText::new(&props.initial_value)
    }
}

fn editor(
    props: TextInputProps,
    placeholder_style: impl Bundle,
    adornment: impl FnOnce(&mut RelatedSpawner<ChildOf>) + Send + Sync + 'static,
) -> impl Bundle {
    let min_height = text_input_min_height(&props);
    let min_width = text_input_min_width(&props);
    let justify = if props.centered { Justify::Center } else { Justify::Left };
    let linebreak = if props.multiline {
        LineBreak::WordBoundary
    } else {
        LineBreak::NoWrap
    };
    let placeholder = props.placeholder.clone();
    let placeholder_font_size = props.font_size;
    let placeholder_centered = props.centered;
    let placeholder_padding_x = props.padding_x;
    let placeholder_padding_y = props.padding_y;
    let editable_text = editable_text(&props);

    let core = TextInputCoreBundle {
        name: Name::new(if props.multiline { "TextArea" } else { "TextInput" }),
        container: TextInputContainer,
        props: TextInputPropsMarker {
            multiline: props.multiline,
        },
        runtime_options: runtime_options(&props),
        value: TextInputValue(props.initial_value.clone()),
        input_widget: bevy::ui_widgets::TextInput,
        editable_text,
        text_layout: TextLayout::new(justify, linebreak),
        text_font: ui_text_font(FontSize::Px(props.font_size)),
        line_height: LineHeight::RelativeToFont(TEXT_INPUT_LINE_HEIGHT),
        text_color: TextColor::default(),
        cursor_style: TextCursorStyle::default(),
        node: Node {
            display: Display::Flex,
            flex_direction: FlexDirection::Row,
            align_items: if props.multiline {
                AlignItems::FlexStart
            } else {
                AlignItems::Center
            },
            justify_content: if props.centered {
                JustifyContent::Center
            } else {
                JustifyContent::FlexStart
            },
            padding: UiRect::axes(Val::Px(props.padding_x), Val::Px(props.padding_y)),
            border: UiRect::all(Val::Px(TEXT_INPUT_BORDER_WIDTH)),
            border_radius: BorderRadius::all(Val::Px(props.border_radius)),
            overflow: Overflow::clip(),
            width: props.width,
            min_width,
            min_height,
            ..default()
        },
    };

    (
        core,
        Children::spawn(SpawnWith(move |parent: &mut RelatedSpawner<ChildOf>| {
            let label = (
                Name::new("TextInputPlaceholder"),
                TextInputPlaceholderLabel {
                    owner: parent.target_entity(),
                },
                Pickable::IGNORE,
                Text::new(placeholder),
                ui_text_font(FontSize::Px(placeholder_font_size)),
                LineHeight::RelativeToFont(TEXT_INPUT_LINE_HEIGHT),
                TextLayout::new(
                    if placeholder_centered {
                        Justify::Center
                    } else {
                        Justify::Left
                    },
                    linebreak,
                ),
                placeholder_style,
                Node {
                    position_type: PositionType::Absolute,
                    left: Val::Px(placeholder_padding_x),
                    right: Val::Px(placeholder_padding_x),
                    top: Val::Px(placeholder_padding_y),
                    ..default()
                },
            );
            #[cfg(feature = "design-system")]
            let label = (label, bevy_flair::prelude::ClassList::new("ly-editor-placeholder"));
            parent.spawn(label);
            adornment(parent);
        })),
    )
}

fn text_input_min_height(props: &TextInputProps) -> Val {
    let line_height = props.min_rows.unwrap_or(1).max(1) as f32 * TEXT_INPUT_LINE_HEIGHT;
    let insets = (props.padding_y + TEXT_INPUT_BORDER_WIDTH) * 2.0;
    if props.multiline && props.font_size > 0.0 {
        Val::Em(line_height + insets / props.font_size)
    } else {
        Val::Px(line_height * props.font_size + insets)
    }
}

fn text_input_min_width(props: &TextInputProps) -> Val {
    match props.min_width {
        Val::Auto => Val::Px(props.padding_x * 2.0 + TEXT_INPUT_BORDER_WIDTH * 2.0 + TEXT_INPUT_MIN_CONTENT_WIDTH),
        min_width => min_width,
    }
}

fn apply_text_input_runtime_options(
    mut commands: Commands,
    options: Query<(Entity, &TextInputRuntimeOptions), Added<TextInputRuntimeOptions>>,
) {
    for (entity, options) in &options {
        let mut entity_commands = commands.entity(entity);

        if options.focusable {
            entity_commands.insert(TabIndex(0));
        }

        if options.select_all_on_focus {
            entity_commands.insert(SelectAllOnFocus);
        }

        if let Some(filter) = &options.filter {
            entity_commands.insert(filter.clone());
        }
    }
}

fn sync_text_input_value_from_editable(
    edit: On<TextEditChange>,
    editable_text: Query<&EditableText, With<TextInputContainer>>,
    mut values: Query<&mut TextInputValue, With<TextInputContainer>>,
) {
    let entity = edit.event_target();
    let Ok(editable_text) = editable_text.get(entity) else {
        return;
    };
    let Ok(mut value) = values.get_mut(entity) else {
        return;
    };
    let current = editable_text.value().to_string();
    if value.0 != current {
        value.0 = current;
    }
}

fn sync_editable_from_text_input_value(
    mut inputs: Query<(&TextInputValue, &mut EditableText), (With<TextInputContainer>, Changed<TextInputValue>)>,
) {
    for (value, mut editable) in &mut inputs {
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

fn sync_text_input_decorations(
    focus: Res<InputFocus>,
    theme: Res<UiTheme>,
    mut inputs: Query<
        (
            Entity,
            &TextInputValue,
            &mut BorderColor,
            &mut TextCursorStyle,
            Has<InteractionDisabled>,
            Has<ThemeBorderColor>,
            Has<ThemeTextColor>,
            Has<ShowPlaceholderWhenFocused>,
        ),
        With<TextInputContainer>,
    >,
    mut placeholders: Query<(&TextInputPlaceholderLabel, &mut Visibility)>,
) {
    let focused = focus.get();
    let cursor = theme.color(&tokens::INPUT_CURSOR);
    let selection = cursor.with_alpha(0.28);
    let unfocused_selection = cursor.with_alpha(0.14);

    for (entity, _, mut border, mut cursor_style, disabled, theme_border, theme_text, _) in &mut inputs {
        let is_focused = !disabled && focused == Some(entity);
        let border_token = if is_focused {
            tokens::INPUT_BORDER_FOCUS
        } else {
            tokens::INPUT_BORDER
        };
        let desired_border = BorderColor::all(theme.color(&border_token));
        if theme_border && *border != desired_border {
            *border = desired_border;
        }
        let desired_cursor = TextCursorStyle {
            color: cursor,
            selection_color: selection,
            unfocused_selection_color: unfocused_selection,
            ..*cursor_style
        };
        if theme_text && *cursor_style != desired_cursor {
            *cursor_style = desired_cursor;
        }
    }

    // Each placeholder already names its owner; avoid scanning all placeholders for every input.
    for (placeholder, mut visibility) in &mut placeholders {
        let Ok((entity, value, _, _, disabled, _, _, show_when_focused)) = inputs.get(placeholder.owner) else {
            continue;
        };
        let is_focused = !disabled && focused == Some(entity);
        let desired = if value.0.is_empty() && (!is_focused || show_when_focused) {
            Visibility::Inherited
        } else {
            Visibility::Hidden
        };
        if *visibility != desired {
            *visibility = desired;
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
    inputs: Query<(&TextInputPropsMarker, &EditableText), With<TextInputContainer>>,
) {
    let Ok((props, editable)) = inputs.get(ev.focused_entity) else {
        return;
    };

    if should_consume_enter(
        ev.input.key_code,
        ev.input.state,
        props.multiline,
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
            .add_systems(
                Update,
                (
                    apply_text_input_runtime_options,
                    sync_editable_from_text_input_value,
                    sync_text_input_decorations,
                ),
            );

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
        prelude::{App, Entity, MinimalPlugins, Window},
        text::TextPlugin,
    };

    use super::*;

    #[derive(bevy::prelude::Resource, Default, Debug, PartialEq)]
    struct DecorationChanges {
        borders: usize,
        cursors: usize,
        placeholders: usize,
    }

    fn observe_decoration_changes(
        borders: Query<bevy::prelude::Ref<BorderColor>, With<TextInputContainer>>,
        cursors: Query<bevy::prelude::Ref<TextCursorStyle>, With<TextInputContainer>>,
        placeholders: Query<bevy::prelude::Ref<Visibility>, With<TextInputPlaceholderLabel>>,
        mut changes: bevy::prelude::ResMut<DecorationChanges>,
    ) {
        use bevy::prelude::DetectChanges;
        changes.borders += borders.iter().filter(|value| value.is_changed()).count();
        changes.cursors += cursors.iter().filter(|value| value.is_changed()).count();
        changes.placeholders += placeholders.iter().filter(|value| value.is_changed()).count();
    }

    // T2: the real constructor and scheduled producer feed an independent Changed consumer.
    // A pure value helper cannot detect redundant ECS writes or missed new owners.
    fn decoration_test_app() -> App {
        let mut app = App::new();
        app.init_resource::<InputFocus>()
            .init_resource::<UiTheme>()
            .init_resource::<DecorationChanges>()
            .add_systems(Update, sync_text_input_decorations)
            .add_systems(bevy::prelude::PostUpdate, observe_decoration_changes);
        app
    }

    #[test]
    fn text_input_equal_frames_do_not_dirty_decorations() {
        let mut app = decoration_test_app();
        app.world_mut().spawn(text_input_with_props(TextInputProps::default()));
        app.update();
        *app.world_mut().resource_mut::<DecorationChanges>() = DecorationChanges::default();

        app.update();
        app.update();

        assert_eq!(
            *app.world().resource::<DecorationChanges>(),
            DecorationChanges::default()
        );
    }

    #[test]
    fn text_input_decorations_follow_current_focus_value_theme_and_new_mounts() {
        let mut app = decoration_test_app();
        let input = app
            .world_mut()
            .spawn(text_input_with_props(TextInputProps::default()))
            .id();
        let placeholder = app.world().get::<Children>(input).unwrap()[0];
        app.update();
        assert_eq!(app.world().get::<Visibility>(placeholder), Some(&Visibility::Inherited));

        app.world_mut().insert_resource(InputFocus::from_entity(input));
        app.update();
        let theme = app.world().resource::<UiTheme>();
        assert_eq!(
            app.world().get::<BorderColor>(input),
            Some(&BorderColor::all(theme.color(&tokens::INPUT_BORDER_FOCUS)))
        );
        assert_eq!(app.world().get::<Visibility>(placeholder), Some(&Visibility::Hidden));

        app.world_mut().entity_mut(input).insert(InteractionDisabled);
        app.update();
        let theme = app.world().resource::<UiTheme>();
        assert_eq!(
            app.world().get::<BorderColor>(input),
            Some(&BorderColor::all(theme.color(&tokens::INPUT_BORDER)))
        );
        assert_eq!(app.world().get::<Visibility>(placeholder), Some(&Visibility::Inherited));

        app.world_mut().get_mut::<TextInputValue>(input).unwrap().0 = "value".into();
        app.world_mut()
            .insert_resource(UiTheme::from_id(crate::theme::ThemeId::DarkFlat));
        app.update();
        assert_eq!(app.world().get::<Visibility>(placeholder), Some(&Visibility::Hidden));
        let cursor = app.world().resource::<UiTheme>().color(&tokens::INPUT_CURSOR);
        assert_eq!(app.world().get::<TextCursorStyle>(input).unwrap().color, cursor);

        let new_input = app
            .world_mut()
            .spawn(text_input_with_props(TextInputProps::default()))
            .id();
        let new_placeholder = app.world().get::<Children>(new_input).unwrap()[0];
        app.update();
        assert_eq!(
            app.world().get::<Visibility>(new_placeholder),
            Some(&Visibility::Inherited)
        );
        assert_eq!(app.world().get::<TextCursorStyle>(new_input).unwrap().color, cursor);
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
            .insert_resource(UiTheme::default())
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
                TextInputPropsMarker { multiline },
                EditableText::new(""),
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

    // The workspace frontend enables design-system; isolated ui_widget runs
    // use --features design-system to cover the DS constructor as well.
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
        .init_resource::<UiTheme>()
        .init_resource::<bevy::ui::UiScale>()
        .init_resource::<bevy::picking::events::PointerState>()
        .add_plugins((bevy::ui_widgets::TextInputPlugin, ThemeTextInputPlugin));
        let window = app
            .world_mut()
            .spawn((Window::default(), bevy::window::PrimaryWindow))
            .id();
        let input = app.world_mut().spawn(text_input("Search")).id();
        let inputs = [input].into_iter();
        #[cfg(feature = "design-system")]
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
