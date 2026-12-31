//! 下拉选择控件
//!
//! 复用 Bevy Button、MenuPopup 和 Popover，选择值由业务调用方确认。
//! 支持单选模式，点击选项后关闭菜单并更新显示。
//!
//! # 用法
//!
//! ```ignore
//! // 创建下拉选择
//! select(
//!     SelectProps {
//!         options: vec![
//!             SelectOption::new("option1", "选项一"),
//!             SelectOption::new("option2", "选项二"),
//!             SelectOption::new("option3", "选项三"),
//!         ],
//!         selected: Some("option1".into()),
//!         placeholder: "请选择...".into(),
//!         ..Default::default()
//!     },
//!     (),
//! )
//!
//! // 监听选择变更
//! app.add_observer(|ev: On<SelectChanged>| {
//!     let value = &ev.event().value;
//! });
//! ```

use bevy::{
    a11y::AccessibilityNode,
    app::{App, Plugin, PreUpdate, PropagateStop},
    asset::Handle,
    ecs::{
        bundle::Bundle,
        component::Component,
        entity::Entity,
        event::EntityEvent,
        hierarchy::{ChildOf, ChildSpawner, Children},
        name::Name,
        observer::On,
        query::{Added, Changed, Has, Or, With, Without},
        reflect::ReflectComponent,
        schedule::IntoScheduleConfigs,
        spawn::{Spawn, SpawnRelated, SpawnWith},
        system::{Commands, Query, Res, ResMut},
    },
    input::{
        ButtonState,
        keyboard::{KeyCode, KeyboardInput},
    },
    input_focus::{FocusCause, FocusGained, FocusedInput, InputFocus, InputFocusVisible, tab_navigation::TabIndex},
    picking::{Pickable, PickingSystems, hover::Hovered},
    reflect::{Reflect, prelude::ReflectDefault},
    text::{LineBreak, TextColor, TextLayout},
    ui::{
        AlignItems, BorderRadius, ComputedNode, Display, FlexDirection, GlobalZIndex, InteractionDisabled,
        JustifyContent, Node, Overflow, OverflowAxis, OverrideClip, ScrollPosition, UiGlobalTransform, UiRect, Val,
        widget::Text,
    },
    ui_widgets::{
        Activate, Button, MenuAction, MenuButton, MenuEvent, MenuFocusState, MenuItem, MenuPopup, RequestClose,
    },
};
use bevy_resvg::prelude::{SvgAsset, UiSvg};

use bevy_flair::prelude::ClassList;

use crate::{design_system::set_class, font_styles::ui_text_font};

/// 选项定义
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectOption {
    /// 选项值（唯一标识）
    pub value: String,
    /// 显示文本
    pub label: String,
}

impl SelectOption {
    pub fn new(value: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            value: value.into(),
            label: label.into(),
        }
    }
}

/// 下拉选择属性
#[derive(Clone, Debug, Default)]
pub struct SelectProps {
    /// 可选项列表
    pub options: Vec<SelectOption>,
    /// 当前选中值
    pub selected: Option<String>,
    /// 占位文本
    pub placeholder: String,
    /// 限制下拉菜单高度，并将菜单和长标签限制在触发器宽度内。
    pub dropdown_max_height: Option<f32>,
    /// 复用调用方登记的下拉箭头。
    pub chevron: Option<Handle<SvgAsset>>,
}

/// 自定义按钮可挂载 `Select` 和 `SelectOptions`，复用标准菜单和键盘交互。
#[derive(Component, Clone, Debug, Reflect)]
#[reflect(Component, Clone)]
pub struct Select {
    /// 当前选中值
    pub selected: Option<String>,
}

/// 选择时只发出 `SelectChanged`，调用方确认后写入 `Select.selected`。
/// 同步草稿和普通选择器无需此标记，继续立即选中。
#[derive(Component)]
pub struct ControlledSelect;

/// 存储选项列表
#[derive(Component, Clone, Debug)]
pub struct SelectOptions(pub Vec<SelectOption>);

/// Fits a scrollable dropdown to its trigger, for options such as full addresses.
#[derive(Component)]
struct SelectDropdownMaxHeight(Option<f32>);

#[derive(Component)]
struct SelectPlaceholder(String);

/// 选择结果变更事件
#[derive(EntityEvent, Clone, Debug)]
pub struct SelectChanged {
    #[event_target]
    pub source: Entity,
    /// 新选中的值
    pub value: String,
}

/// 显示当前选中文本的标记
#[derive(Component, Default, Clone, Debug, Reflect)]
#[reflect(Component, Clone, Default)]
struct SelectDisplay;

/// 下拉弹出面板标记
#[derive(Component, Debug)]
struct SelectDropdown {
    /// 触发器实体
    trigger: Entity,
}

/// 下拉菜单选项标记
#[derive(Component, Clone, Debug)]
struct SelectItemValue(pub String);

/// Choice state shared by value selectors and business-owned selection menus.
#[derive(Component, Clone, Copy, Default)]
pub struct SelectMenuItem {
    pub selected: bool,
}

impl SelectMenuItem {
    pub fn accessibility(self, label: String) -> AccessibilityNode {
        let mut node = accesskit::Node::new(accesskit::Role::MenuItemRadio);
        node.set_label(label);
        node.set_toggled(if self.selected {
            accesskit::Toggled::True
        } else {
            accesskit::Toggled::False
        });
        AccessibilityNode(node)
    }

    fn classes(self) -> ClassList {
        // Action menus fill the focused row. Selects reserve the fill for the committed value.
        let mut classes = ClassList::new("ly-select-option");
        if self.selected {
            classes.add("is-selected");
        }
        classes
    }
}

/// 创建下拉选择控件。
///
/// # 参数
/// * `props` - 选择属性
/// * `overrides` - 额外的 Bundle 组件
pub fn select<B: Bundle>(props: SelectProps, overrides: B) -> impl Bundle {
    let bounded = props.dropdown_max_height.is_some();
    let selection = props
        .selected
        .as_ref()
        .and_then(|value| props.options.iter().find(|option| &option.value == value));
    let caption_class = if selection.is_some() {
        "ly-select-caption"
    } else {
        "ly-select-caption is-placeholder"
    };
    let display_text = selection.map_or_else(|| props.placeholder.clone(), |option| option.label.clone());
    let class = ClassList::new(if bounded {
        "ly-select-bounded"
    } else {
        "select ly-select-value"
    });

    (
        Node {
            display: Display::Flex,
            flex_direction: FlexDirection::Row,
            align_items: AlignItems::Center,
            justify_content: JustifyContent::SpaceBetween,
            padding: UiRect::axes(Val::Px(12.0), Val::Px(8.0)),
            border_radius: BorderRadius::all(Val::Px(8.0)),
            min_width: if bounded { Val::ZERO } else { Val::Px(120.0) },
            max_width: if bounded { Val::Percent(100.0) } else { Val::Auto },
            min_height: Val::Px(40.0),
            ..Default::default()
        },
        Select {
            selected: props.selected,
        },
        Name::new("Select"),
        Button,
        class,
        SelectPlaceholder(props.placeholder),
        SelectOptions(props.options),
        SelectDropdownMaxHeight(props.dropdown_max_height),
        Hovered::default(),
        TabIndex(0),
        PropagateStop::<TextColor>::default(),
        overrides,
        Children::spawn((
            SpawnWith(move |parent: &mut ChildSpawner| {
                let value = (
                    SelectDisplay,
                    Pickable::IGNORE,
                    ui_text_font(if bounded { 13.0 } else { 14.0 }),
                    ClassList::new(caption_class),
                    Text::new(display_text),
                );
                if bounded {
                    parent.spawn((
                        Node {
                            flex_grow: 1.0,
                            min_width: Val::ZERO,
                            ..Default::default()
                        },
                        TextLayout::linebreak(LineBreak::WordOrCharacter),
                        value,
                    ));
                } else {
                    parent.spawn((
                        Node {
                            flex_grow: 1.0,
                            ..super::text_clip_node()
                        },
                        Pickable::IGNORE,
                        bevy::ecs::children![(TextLayout::no_wrap(), value)],
                    ));
                }
            }),
            Spawn((
                Pickable::IGNORE,
                Node {
                    margin: UiRect::left(Val::Px(8.0)),
                    flex_shrink: 0.0,
                    ..Default::default()
                },
                Children::spawn(SpawnWith(move |arrow: &mut ChildSpawner| {
                    if let Some(chevron) = props.chevron {
                        arrow.spawn((
                            UiSvg(chevron),
                            TextColor::default(),
                            Node {
                                width: Val::Px(16.0),
                                height: Val::Px(16.0),
                                ..Default::default()
                            },
                            ClassList::new("ly-select-arrow"),
                            Pickable::IGNORE,
                        ));
                    } else {
                        arrow.spawn((
                            Text::new("▼"),
                            ui_text_font(10.0),
                            ClassList::new("ly-select-arrow"),
                            Pickable::IGNORE,
                        ));
                    }
                })),
            )),
        )),
    )
}

/// Open lazily. A newly opened dropdown always reads the latest available choices.
fn activate_select(
    event: On<Activate>,
    selects: Query<
        (&Select, &SelectOptions, Option<&SelectDropdownMaxHeight>, &Children),
        Without<InteractionDisabled>,
    >,
    dropdowns: Query<(), With<SelectDropdown>>,
    mut commands: Commands,
) {
    let trigger = event.entity;
    let Ok((select, options, limits, children)) = selects.get(trigger) else {
        return;
    };
    if let Some(panel) = children.iter().copied().find(|child| dropdowns.contains(*child)) {
        commands.trigger(MenuEvent {
            source: panel,
            action: MenuAction::CloseAll,
        });
        return;
    }
    if options.0.is_empty() {
        return;
    }

    let selected = select.selected.clone();
    let options = options.0.clone();
    let max_height = limits.and_then(|limits| limits.0);
    commands.entity(trigger).with_children(move |children| {
        children.spawn((
            select_dropdown_bundle(trigger, selected, options, max_height),
            crate::EnhancedScroll,
            crate::OverscrollBehavior::Contain,
        ));
    });
}

/// 构建下拉面板 Bundle
///
/// 绝对定位弹出层，包含选项列表。
fn select_dropdown_bundle(
    trigger: Entity,
    selected_value: Option<String>,
    opts: Vec<SelectOption>,
    max_height: Option<f32>,
) -> impl Bundle {
    let bounded = max_height.is_some();
    let design = (
        crate::design_system::ForeignOverlay {
            return_focus: Some(trigger),
            backdrop: None,
        },
        ClassList::new(if bounded {
            "ly-select-bounded-menu"
        } else {
            "menu ly-select-menu"
        }),
    );
    let placement = crate::design_system::AnchoredPlacement {
        align: bevy::ui_widgets::popover::PopoverAlign::End,
        ..Default::default()
    };
    (
        Node {
            position_type: bevy::ui::PositionType::Absolute,
            display: Display::Flex,
            flex_direction: FlexDirection::Column,
            min_width: Val::Percent(100.0),
            width: if bounded { Val::Percent(100.0) } else { Val::Auto },
            max_height: max_height.map(Val::Px).unwrap_or(Val::Auto),
            overflow: Overflow {
                x: OverflowAxis::Clip,
                y: OverflowAxis::Scroll,
            },
            padding: UiRect::axes(Val::Px(4.0), Val::Px(4.0)),
            border_radius: BorderRadius::all(Val::Px(8.0)),
            ..Default::default()
        },
        Name::new("SelectDropdown"),
        MenuPopup::default(),
        MenuFocusState::Open,
        SelectDropdown { trigger },
        design,
        PropagateStop::<TextColor>::default(),
        GlobalZIndex(120),
        OverrideClip,
        placement,
        // 动态生成选项列表
        Children::spawn(SpawnWith(move |spawner: &mut ChildSpawner| {
            let mut first = None;
            let mut current = None;
            for opt in opts {
                let selected = selected_value.as_ref() == Some(&opt.value);
                let entity = spawner.spawn(select_item_bundle(opt, selected, bounded)).id();
                first.get_or_insert(entity);
                if selected {
                    current = Some(entity);
                }
            }
            if let Some(target) = current.or(first) {
                let world = spawner.world_mut();
                let cause = if world.resource::<InputFocusVisible>().0 {
                    FocusCause::Navigated
                } else {
                    FocusCause::Pressed
                };
                world.resource_mut::<InputFocus>().set(target, cause);
            }
        })),
    )
}

/// 构建下拉选项 Bundle
///
/// 单个选项行：全宽、圆角、主题色区分选中/未选中状态。
fn select_item_bundle(opt: SelectOption, selected: bool, bounded: bool) -> impl Bundle {
    let choice = SelectMenuItem { selected };
    (
        Node {
            display: Display::Flex,
            align_items: AlignItems::Center,
            padding: UiRect::axes(Val::Px(12.0), Val::Px(6.0)),
            width: Val::Percent(100.0),
            min_width: Val::ZERO,
            flex_shrink: 0.0,
            border_radius: BorderRadius::all(Val::Px(4.0)),
            ..Default::default()
        },
        MenuItem,
        choice,
        choice.accessibility(opt.label.clone()),
        choice.classes(),
        Hovered::default(),
        TabIndex(0),
        SelectItemValue(opt.value),
        bevy::ecs::children![(
            Text::new(opt.label),
            ui_text_font(13.0),
            Node {
                min_width: Val::ZERO,
                width: if bounded { Val::Percent(100.0) } else { Val::Auto },
                flex_grow: 1.0,
                ..Default::default()
            },
            TextLayout::linebreak(LineBreak::WordOrCharacter),
            Pickable::IGNORE,
        )],
    )
}

fn reveal_focused_option(
    event: On<FocusGained>,
    focus: Res<InputFocus>,
    options: Query<(&ChildOf, &ComputedNode, &UiGlobalTransform), With<SelectMenuItem>>,
    menus: Query<(&ComputedNode, &UiGlobalTransform, &ScrollPosition), With<MenuPopup>>,
    mut commands: Commands,
) {
    if focus.get() != Some(event.entity) {
        return;
    }
    let Ok((parent, option, position)) = options.get(event.entity) else {
        return;
    };
    let entity = parent.parent();
    let Ok((viewport, origin, scroll)) = menus.get(entity) else {
        return;
    };
    let center = position.translation.y - origin.translation.y;
    let half_viewport = viewport.size().y / 2.0;
    let half_option = option.size().y / 2.0;
    let top = center - half_option + half_viewport;
    let bottom = center + half_option - half_viewport;
    let delta = if top < 0.0 { top } else { bottom.max(0.0) };
    if delta.abs() >= 1.0 {
        let mut offset = scroll.0;
        offset.y += delta * viewport.inverse_scale_factor();
        commands.trigger(crate::ScrollToOffset {
            entity,
            offset,
            behavior: crate::ScrollBehavior::Instant,
        });
    }
}

// Bevy moves menu focus on arrow keys without switching the focus-visible
// flag. A pointer-opened menu must reveal focus once keyboard navigation starts.
fn show_menu_keyboard_focus(
    event: On<FocusedInput<KeyboardInput>>,
    controls: Query<(), Or<(With<Select>, With<MenuItem>, With<MenuButton>)>>,
    mut visible: ResMut<InputFocusVisible>,
) {
    if !visible.0
        && event.input.state == ButtonState::Pressed
        && matches!(
            event.input.key_code,
            KeyCode::Enter | KeyCode::Space | KeyCode::ArrowUp | KeyCode::ArrowDown | KeyCode::Home | KeyCode::End
        )
        && controls.contains(event.focused_entity)
    {
        visible.0 = true;
    }
}

fn select_item_activated(
    ev: On<Activate>,
    items: Query<(&SelectItemValue, &ChildOf)>,
    dropdowns: Query<&SelectDropdown>,
    mut selects: Query<(&mut Select, &SelectOptions, Has<ControlledSelect>), Without<InteractionDisabled>>,
    mut focus: ResMut<InputFocus>,
    mut commands: Commands,
) {
    let Ok((item, parent)) = items.get(ev.entity) else {
        return;
    };
    let Ok(dropdown) = dropdowns.get(parent.0) else {
        return;
    };
    // The popup is a snapshot. An asynchronous refresh can remove an option
    // before the press is released, even within the same frame.
    if let Ok((mut select, options, controlled)) = selects.get_mut(dropdown.trigger)
        && options.0.iter().any(|option| option.value == item.0)
    {
        if !controlled && select.selected.as_ref() != Some(&item.0) {
            select.selected = Some(item.0.clone());
        }
        commands.trigger(SelectChanged {
            source: dropdown.trigger,
            value: item.0.clone(),
        });
    }
    focus.set(dropdown.trigger, FocusCause::Navigated);
    commands.entity(parent.0).try_despawn();
}

fn select_menu_event(
    mut event: On<MenuEvent>,
    dropdowns: Query<&SelectDropdown>,
    mut focus: ResMut<InputFocus>,
    parents: Query<&ChildOf>,
    mut commands: Commands,
) {
    let panel = event.event_target();
    let Ok(dropdown) = dropdowns.get(panel) else {
        return;
    };
    event.propagate(false);
    match event.action {
        MenuAction::CloseAll => {
            // An outside click has already moved focus to its destination.
            if focus.get() == Some(dropdown.trigger) {
                // The trigger press already closed the menu by moving focus.
                // Consume that press so its release cannot reopen the menu.
                commands.entity(dropdown.trigger).remove::<bevy::ui::Pressed>();
            } else if focus.get().is_some_and(|target| {
                target == panel || parents.iter_ancestors(target).any(|ancestor| ancestor == panel)
            }) {
                focus.set(dropdown.trigger, FocusCause::Navigated);
            }
            commands.entity(panel).try_despawn();
        }
        MenuAction::FocusRoot => focus.set(dropdown.trigger, FocusCause::Navigated),
        _ => {}
    }
}

fn close_select_menu(mut event: On<RequestClose>, dropdowns: Query<(), With<SelectDropdown>>, mut commands: Commands) {
    let panel = event.event_target();
    if dropdowns.contains(panel) {
        event.propagate(false);
        commands.trigger(MenuEvent {
            source: panel,
            action: MenuAction::CloseAll,
        });
    }
}

fn sync_select_display(
    changed: Query<
        (Entity, &Select, &SelectOptions, &SelectPlaceholder),
        Or<(Changed<Select>, Changed<SelectOptions>)>,
    >,
    children: Query<&Children>,
    mut displays: Query<(&mut Text, &mut ClassList), With<SelectDisplay>>,
) {
    for (trigger, select, options, placeholder) in &changed {
        let selection = select
            .selected
            .as_ref()
            .and_then(|value| options.0.iter().find(|option| &option.value == value));
        let label = selection.map_or(&placeholder.0, |option| &option.label);
        if let Some(display) = children.iter_descendants(trigger).find(|e| displays.contains(*e))
            && let Ok((mut text, mut classes)) = displays.get_mut(display)
        {
            if text.0 != *label {
                text.0.clone_from(label);
            }
            set_class(&mut classes, "is-placeholder", selection.is_none());
        }
    }
}

// Keep focus on a stable option when a label or the committed value changes.
// If the available choices change under the pointer, dismiss the old menu.
fn refresh_open_select(
    menus: Query<(Entity, &SelectDropdown, &Children)>,
    changed: Query<
        (&Select, &SelectOptions, Has<InteractionDisabled>),
        Or<(Changed<Select>, Changed<SelectOptions>, Added<InteractionDisabled>)>,
    >,
    mut items: Query<(
        &SelectItemValue,
        &mut SelectMenuItem,
        &mut ClassList,
        &mut AccessibilityNode,
        &Children,
    )>,
    mut labels: Query<&mut Text>,
    mut commands: Commands,
) {
    for (panel, dropdown, rows) in &menus {
        let Ok((select, options, disabled)) = changed.get(dropdown.trigger) else {
            continue;
        };
        if disabled
            || rows.len() != options.0.len()
            || rows
                .iter()
                .copied()
                .zip(&options.0)
                .any(|(row, option)| !items.get(row).is_ok_and(|(value, ..)| value.0 == option.value))
        {
            commands.trigger(MenuEvent {
                source: panel,
                action: MenuAction::CloseAll,
            });
            continue;
        }
        for (row, option) in rows.iter().copied().zip(&options.0) {
            let Ok((_, mut state, mut classes, mut a11y, children)) = items.get_mut(row) else {
                continue;
            };
            let selected = select.selected.as_ref() == Some(&option.value);
            if state.selected != selected {
                state.selected = selected;
                set_class(&mut classes, "is-selected", selected);
                a11y.set_toggled(if selected {
                    accesskit::Toggled::True
                } else {
                    accesskit::Toggled::False
                });
            }
            if a11y.label() != Some(option.label.as_str()) {
                a11y.set_label(option.label.clone());
                if let Ok(mut text) = labels.get_mut(children[0]) {
                    text.0.clone_from(&option.label);
                }
            }
        }
    }
}

/// 下拉选择插件
pub struct SelectPlugin;

impl Plugin for SelectPlugin {
    fn build(&self, app: &mut App) {
        app.add_observer(activate_select)
            .add_observer(select_menu_event)
            .add_observer(close_select_menu)
            .add_observer(select_item_activated)
            .add_observer(reveal_focused_option)
            .add_observer(show_menu_keyboard_focus)
            .add_systems(
                PreUpdate,
                (sync_select_display, refresh_open_select).in_set(PickingSystems::Last),
            );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::ui_widgets::MenuPlugin;
    use bevy::{
        asset::AssetPlugin,
        camera::{ComputedCameraValues, RenderTargetInfo, Viewport, visibility::VisibilityPlugin},
        image::{ImagePlugin, TextureAtlasLayout},
        input::InputPlugin,
        input_focus::{InputFocusPlugin, tab_navigation::TabNavigationPlugin},
        mesh::{Mesh, skinning::SkinnedMeshInverseBindposes},
        picking::DefaultPickingPlugins,
        prelude::*,
        text::{
            Font, FontAtlasSet, FontCx, LayoutCx, RemSize, ScaleCx, TextIterScratch, TextLayoutInfo, TextPipeline,
            detect_text_needs_rerender, load_font_assets_into_font_collection,
        },
        ui::UiPlugin,
        window::WindowPlugin,
    };

    #[test]
    fn select_keeps_long_values_clear_of_the_arrow_and_wraps_bounded_labels() {
        const SHORT_LABEL: &str = "设备 ID";
        const LONG_LABEL: &str = "[2001:db8:abcd:1234:5678:90ab:cdef:1234]:12121";
        let mut app = App::new();
        app.add_plugins((
            MinimalPlugins,
            AssetPlugin::default(),
            ImagePlugin::default(),
            InputPlugin,
            InputFocusPlugin,
            WindowPlugin::default(),
            TransformPlugin,
            DefaultPickingPlugins,
            UiPlugin,
            SelectPlugin,
        ))
        .init_asset::<TextureAtlasLayout>()
        .init_asset::<Font>()
        .init_resource::<FontAtlasSet>()
        .init_resource::<FontCx>()
        .init_resource::<LayoutCx>()
        .init_resource::<RemSize>()
        .init_resource::<ScaleCx>()
        .init_resource::<TextPipeline>()
        .init_resource::<TextIterScratch>()
        .add_systems(
            PostUpdate,
            (load_font_assets_into_font_collection, detect_text_needs_rerender).chain(),
        );
        let font = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../frontend/assets/fonts/NotoSansCJKsc-Regular.otf"
        ))
        .unwrap();
        app.world_mut()
            .resource_mut::<Assets<Font>>()
            .insert(AssetId::default(), Font::from_bytes(font))
            .unwrap();
        let viewport = UVec2::new(390, 720);
        app.world_mut().spawn((
            Camera2d,
            Camera {
                computed: ComputedCameraValues {
                    target_info: Some(RenderTargetInfo {
                        physical_size: viewport,
                        scale_factor: 1.0,
                    }),
                    ..default()
                },
                viewport: Some(Viewport {
                    physical_size: viewport,
                    ..default()
                }),
                ..default()
            },
        ));

        let options = vec![
            SelectOption::new("id", SHORT_LABEL),
            SelectOption::new("ip", LONG_LABEL),
        ];
        let compact = app
            .world_mut()
            .spawn(select(
                SelectProps {
                    options: options.clone(),
                    selected: Some("ip".into()),
                    ..default()
                },
                (),
            ))
            .id();
        app.world_mut().get_mut::<Node>(compact).unwrap().width = Val::Px(172.0);
        let trigger = app
            .world_mut()
            .spawn(select(
                SelectProps {
                    options: options.clone(),
                    selected: Some("id".into()),
                    dropdown_max_height: Some(196.0),
                    ..default()
                },
                (),
            ))
            .id();
        app.world_mut().get_mut::<Node>(trigger).unwrap().width = Val::Px(172.0);
        let display = app.world().get::<Children>(trigger).unwrap()[0];
        let dropdown = app
            .world_mut()
            .spawn((
                select_dropdown_bundle(trigger, Some("id".into()), options, Some(196.0)),
                ChildOf(trigger),
            ))
            .id();
        let rows: Vec<Entity> = app.world().get::<Children>(dropdown).unwrap().iter().collect();
        app.update();
        app.update();

        // A text node can report the expected width while its glyphs paint past it.
        let (_, clip) = app
            .world_mut()
            .query_filtered::<(&Text, &bevy::ui::CalculatedClip), With<SelectDisplay>>()
            .iter(app.world())
            .find(|(text, _)| text.0 == LONG_LABEL)
            .expect("the single-line value must inherit its clipping boundary");
        let center = |entity| app.world().get::<UiGlobalTransform>(entity).unwrap().translation;
        let arrow = app.world().get::<Children>(compact).unwrap()[1];
        assert!(clip.contains_point(center(compact)));
        assert!(!clip.contains_point(center(arrow)));

        let line_count = |world: &World, text: Entity| {
            let layout = world.get::<TextLayoutInfo>(text).unwrap();
            let node = world.get::<ComputedNode>(text).unwrap();
            assert!(
                layout.size.x <= node.size().x + 1.0,
                "label exceeds the available width"
            );
            layout
                .glyphs
                .iter()
                .map(|glyph| glyph.line_index)
                .max()
                .expect("label has no visible glyphs")
                + 1
        };
        assert_eq!(line_count(app.world(), display), 1);
        let row_label = |row, label| {
            app.world()
                .get::<Children>(row)
                .unwrap()
                .iter()
                .find(|&child| app.world().get::<Text>(child).is_some_and(|text| text.0 == label))
                .unwrap()
        };
        assert_eq!(line_count(app.world(), row_label(rows[0], SHORT_LABEL)), 1);
        assert!(line_count(app.world(), row_label(rows[1], LONG_LABEL)) > 1);

        app.world_mut().get_mut::<Select>(trigger).unwrap().selected = Some("ip".into());
        app.update();
        app.update();
        assert!((2..=4).contains(&line_count(app.world(), display)));
    }

    #[test]
    fn newly_opened_select_keeps_focus_and_accepts_selection() {
        let mut app = App::new();
        // Use real visibility propagation and focus navigation; no window or GPU.
        app.add_plugins((
            TaskPoolPlugin::default(),
            VisibilityPlugin,
            InputFocusPlugin,
            MenuPlugin,
            TabNavigationPlugin,
            SelectPlugin,
        ));
        app.init_resource::<Assets<Mesh>>()
            .init_resource::<Assets<SkinnedMeshInverseBindposes>>();
        for (controlled, expected, caption) in [(false, "a", "Alpha"), (true, "b", "Beta")] {
            let trigger = app
                .world_mut()
                .spawn(select(
                    SelectProps {
                        options: vec![SelectOption::new("a", "Alpha"), SelectOption::new("b", "Beta")],
                        selected: Some("b".into()),
                        ..default()
                    },
                    (),
                ))
                .id();
            if controlled {
                app.world_mut().entity_mut(trigger).insert(ControlledSelect);
            }
            app.update();
            app.world_mut().trigger(Activate { entity: trigger });
            app.world_mut().flush();
            app.update();
            app.update();
            let dropdown = app
                .world_mut()
                .query_filtered::<Entity, With<SelectDropdown>>()
                .single(app.world())
                .expect("newly opened dropdown must survive its first frames");
            let focused = app.world().resource::<InputFocus>().get().unwrap();
            assert_eq!(
                app.world()
                    .get::<SelectItemValue>(focused)
                    .map(|value| value.0.as_str()),
                Some("b"),
                "opening the dropdown focuses the current option"
            );
            let first = app
                .world_mut()
                .query::<(Entity, &SelectItemValue)>()
                .iter(app.world())
                .find(|(_, value)| value.0 == "a")
                .unwrap()
                .0;
            app.world_mut().trigger(Activate { entity: first });
            app.world_mut().flush();
            assert_eq!(
                app.world().get::<Select>(trigger).unwrap().selected.as_deref(),
                Some(expected)
            );
            assert!(
                app.world().get_entity(dropdown).is_err(),
                "selection closes the dropdown"
            );
            app.update();
            let display = app
                .world_mut()
                .query_filtered::<&Text, With<SelectDisplay>>()
                .single(app.world())
                .unwrap();
            assert_eq!(display.0, caption);
            app.world_mut().despawn(trigger);
        }
    }

    #[test]
    fn open_select_does_not_submit_an_option_removed_by_refresh() {
        let mut app = App::new();
        app.add_plugins((InputFocusPlugin, SelectPlugin));
        let trigger = app
            .world_mut()
            .spawn(select(
                SelectProps {
                    options: vec![SelectOption::new("a", "Alpha"), SelectOption::new("b", "Beta")],
                    selected: Some("b".into()),
                    ..default()
                },
                (),
            ))
            .id();
        app.world_mut().trigger(Activate { entity: trigger });
        app.world_mut().flush();
        let removed = app
            .world_mut()
            .query::<(Entity, &SelectItemValue)>()
            .iter(app.world())
            .find(|(_, item)| item.0 == "a")
            .unwrap()
            .0;
        app.update();
        let focused = app.world().resource::<InputFocus>().get();
        app.world_mut().get_mut::<SelectOptions>(trigger).unwrap().0[0].label = "Renamed".into();
        app.update();
        assert_eq!(app.world().resource::<InputFocus>().get(), focused);
        assert_eq!(
            app.world().get::<AccessibilityNode>(removed).unwrap().label(),
            Some("Renamed")
        );

        app.world_mut().get_mut::<SelectOptions>(trigger).unwrap().0.remove(0);
        app.world_mut().trigger(Activate { entity: removed });
        app.world_mut().flush();
        assert_eq!(
            app.world().get::<Select>(trigger).unwrap().selected.as_deref(),
            Some("b")
        );
        assert_eq!(app.world().resource::<InputFocus>().get(), Some(trigger));
    }
}
