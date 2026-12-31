//! 模态对话框控件
//!
//! 提供全屏遮罩 + 居中弹窗的模态对话框组件，所有样式通过主题 Token 驱动，
//! 不含业务逻辑。
//!
//! # 结构层级
//!
//! ```text
//! DialogOverlay          ← 全屏半透明遮罩，点击空白区域可关闭
//!   └─ DialogContainer   ← 居中弹窗卡片
//!        ├─ DialogHeader ← 标题栏（标题文字 + 关闭按钮）
//!        ├─ DialogBody   ← 内容区域（由调用方填充）
//!        └─ DialogFooter ← 底部操作栏（可选，由调用方填充）
//! ```
//!
//! # 组件标记
//! * [`DialogOverlay`]   — 遮罩层
//! * [`DialogContainer`] — 弹窗容器
//! * [`DialogHeader`]    — 标题栏
//! * [`DialogBody`]      — 内容区域
//! * [`DialogFooter`]    — 底部操作栏
//!
//! # 事件
//! * [`RequestDialogClose`] — 定向关闭当前窗口，业务可接管取消与清理
//!
//! # 公开 API
//! * [`spawn_dialog`]             — 创建无底部操作栏的对话框
//! * [`spawn_dialog_with_footer`] — 创建带底部操作栏的对话框
//! * [`dialog_field`]             — 创建表单字段（标签 + 输入控件）

use bevy::{
    app::{App, Plugin},
    ecs::{
        bundle::Bundle,
        children,
        component::Component,
        entity::Entity,
        event::EntityEvent,
        hierarchy::ChildOf,
        observer::On,
        query::With,
        spawn::{Spawn, SpawnRelated, SpawnWith, SpawnableList},
        system::{Commands, Query, SystemParam},
    },
    picking::events::{PointerClick, PointerPress, PointerRelease},
    prelude::{Children, Name, Text, World},
    text::{FontSize, FontWeight},
    ui::{
        AlignItems, BorderRadius, Display, FlexDirection, FlexWrap, GlobalZIndex, JustifyContent, Node, Overflow,
        PositionType, ScrollPosition, UiRect, Val,
    },
    ui_widgets::{Activate, Button, ModalDialogBarrier},
};

use bevy_resvg::prelude::UiSvg;

use crate::{
    Elevation, ThemeBoxShadow,
    font_styles::ui_text_font,
    theme::{ThemeBackgroundColor, ThemeBorderColor, ThemeFontColor, ThemeTextColor},
    tokens,
};

/// Scope input and action lookup to the nearest dialog. For multi-field forms
/// identify each field explicitly instead of taking the first text box.
#[derive(SystemParam)]
pub struct DialogForm<'w, 's> {
    parents: Query<'w, 's, &'static ChildOf>,
    children: Query<'w, 's, &'static Children>,
    overlays: Query<'w, 's, (), With<DialogOverlay>>,
    inputs: Query<'w, 's, &'static crate::TextInputValue>,
}

impl DialogForm<'_, '_> {
    pub fn field(&self, button: Entity, matches: impl FnMut(&Entity) -> bool) -> Option<Entity> {
        let overlay = self.overlay(button)?;
        self.children.iter_descendants(overlay).find(matches)
    }

    pub fn overlay(&self, control: Entity) -> Option<Entity> {
        self.parents
            .iter_ancestors(control)
            .find(|entity| self.overlays.contains(*entity))
    }

    /// Single-input dialogs only.
    pub fn text(&self, button: Entity) -> Option<&str> {
        self.text_input(button).map(|(_, text)| text)
    }

    /// Return the editor with the value so validation can target the same field.
    pub fn text_input(&self, button: Entity) -> Option<(Entity, &str)> {
        let entity = self.field(button, |entity| self.inputs.contains(*entity))?;
        Some((entity, self.inputs.get(entity).ok()?.0.as_str()))
    }
}

// ─── 组件标记 ────────────────────────────────────────────

/// 对话框遮罩层标记
///
/// 覆盖全屏的半透明背景，点击非弹窗区域通过 [`RequestDialogClose`] 关闭当前对话框。
#[derive(Component)]
#[require(ModalDialogBarrier)]
pub struct DialogOverlay;

/// Opt-in task surface. The application supplies breakpoint and safe-area layout.
#[derive(Component)]
pub struct TaskDialogSurface;

/// A task panel keeps the same content entities when the viewport changes.
#[derive(Component, Clone, Copy)]
pub struct TaskDialogPanel {
    pub desktop_width: f32,
    pub desktop_height: f32,
}

/// The owner handles close requests (cancel, busy policy, preview cleanup).
#[derive(Component)]
pub struct ManagedDialogClose;

/// Close one dialog. Requests from a header bubble to its own overlay.
#[derive(EntityEvent)]
#[entity_event(propagate, auto_propagate)]
pub struct RequestDialogClose {
    pub entity: Entity,
}

/// 对话框容器标记
///
/// 居中显示的弹窗卡片，通过全局 Observer 阻止 Pointer 事件冒泡到遮罩层。
#[derive(Component)]
// The design system already owns the modal tab group and initial focus.
// Bevy's ModalDialog would select the last control again after 100 ms.
pub struct DialogContainer;

/// 对话框标题栏标记
///
/// 水平布局：左侧标题文字 + 右侧关闭按钮，底部带分割线。
#[derive(Component)]
pub struct DialogHeader;

/// 对话框内容区域标记
///
/// 垂直布局容器，由调用方通过 `body_builder` 闭包填充内容。
#[derive(Component)]
pub struct DialogBody;

/// 对话框底部操作栏标记
///
/// 水平布局，按钮右对齐，顶部带分割线。
/// 仅在提供 `footer_builder` 时才会创建。
#[derive(Component)]
pub struct DialogFooter;

pub(crate) fn shell_node() -> Node {
    Node {
        display: Display::Flex,
        width: Val::Percent(100.0),
        min_height: Val::ZERO,
        flex_direction: FlexDirection::Column,
        overflow: Overflow::clip(),
        ..Default::default()
    }
}

pub(crate) fn header_node() -> Node {
    Node {
        align_items: AlignItems::Center,
        justify_content: JustifyContent::SpaceBetween,
        flex_shrink: 0.0,
        ..Default::default()
    }
}

pub(crate) fn body_node() -> Node {
    Node {
        flex_direction: FlexDirection::Column,
        flex_grow: 1.0,
        min_height: Val::ZERO,
        overflow: Overflow::scroll_y(),
        ..Default::default()
    }
}

pub(crate) fn footer_node() -> Node {
    Node {
        flex_wrap: FlexWrap::Wrap,
        flex_shrink: 0.0,
        align_items: AlignItems::Center,
        justify_content: JustifyContent::FlexEnd,
        ..Default::default()
    }
}

// ─── 事件 ────────────────────────────────────────────────

// ─── Bundle 构建函数 ─────────────────────────────────────
//
// 将对话框各层级的 Bundle 构建逻辑拆分为独立函数，
// 避免 `spawn_dialog_with_footer` 中嵌套过深，便于阅读和维护。

/// 构建遮罩层 Bundle
///
/// 全屏绝对定位、居中对齐子节点、半透明背景色。
/// 注册为 [`Button`] 以接收点击事件（用于点击空白关闭）。
pub fn dialog_overlay_bundle() -> impl Bundle {
    (Name::new("DialogOverlay"), DialogOverlay, dialog_surface_bundle())
}

/// Modal surface for a caller with its own close policy and Back capability.
pub fn dialog_surface_bundle() -> impl Bundle {
    (
        Button,
        Node {
            position_type: PositionType::Absolute,
            width: Val::Percent(100.0),
            height: Val::Percent(100.0),
            display: Display::Flex,
            justify_content: JustifyContent::Center,
            align_items: AlignItems::Center,
            ..Default::default()
        },
        ThemeBackgroundColor(tokens::DIALOG_OVERLAY),
        GlobalZIndex(100),
    )
}

/// Shared task card; callers may supply their own header/body/footer.
pub fn task_dialog_panel_bundle(width: f32, height: f32) -> impl Bundle {
    (
        container_bundle(width),
        TaskDialogPanel {
            desktop_width: width,
            desktop_height: height,
        },
    )
}

/// 构建弹窗容器 Bundle
///
/// 普通窗口使用遮罩扣除安全区、外边距与键盘后的空间。任务窗口由宿主设置断点尺寸。
/// 通过全局 Observer 阻止 Pointer 事件冒泡到遮罩层。
fn container_bundle(width: f32) -> impl Bundle {
    (
        Name::new("DialogContainer"),
        DialogContainer,
        crate::design_system::modal_accessibility(None),
        bevy::input_focus::tab_navigation::TabIndex(-1),
        Node {
            width: Val::Px(width),
            max_width: Val::Percent(92.0),
            max_height: Val::Percent(100.0),
            border_radius: BorderRadius::all(Val::Px(14.0)),
            border: UiRect::all(Val::Px(1.0)),
            ..shell_node()
        },
        ThemeBackgroundColor(tokens::DIALOG_BG),
        ThemeBorderColor(tokens::DIALOG_BORDER),
        // 弹窗投影
        ThemeBoxShadow(Elevation::E4),
    )
}

/// Heading text shared by standard slots and dialogs with Back navigation.
pub fn dialog_heading_copy(title: String, description: Option<String>) -> impl Bundle {
    (
        Node {
            flex_direction: FlexDirection::Column,
            flex_grow: 1.0,
            min_width: Val::ZERO,
            row_gap: Val::Px(4.0),
            ..Default::default()
        },
        ThemeFontColor(tokens::TEXT_PRIMARY),
        Children::spawn(SpawnWith(move |header: &mut bevy::ecs::hierarchy::ChildSpawner| {
            header.spawn((
                Text::new(title),
                bevy_flair::prelude::ClassList::new("ly-dialog-title"),
                ui_text_font(FontSize::Px(18.0)).with_font_weight(FontWeight::SEMIBOLD),
                bevy::text::LineHeight::RelativeToFont(1.35),
            ));
            if let Some(description) = description {
                header.spawn((
                    Text::new(description),
                    bevy_flair::prelude::ClassList::new("ly-dialog-description"),
                    ui_text_font(FontSize::Px(13.0)),
                    bevy::text::LineHeight::RelativeToFont(1.55),
                    ThemeTextColor(tokens::TEXT_MUTED),
                ));
            }
        })),
    )
}

/// 构建标题栏 Bundle
///
/// 包含标题文字和可选的关闭按钮，底部带分割线。
fn header_bundle(title: String, description: Option<String>, close_button: Option<(String, UiSvg)>) -> impl Bundle {
    (
        Name::new("DialogHeader"),
        DialogHeader,
        Node {
            padding: UiRect::axes(Val::Px(24.0), Val::Px(20.0)),
            border: UiRect::bottom(Val::Px(1.0)),
            ..header_node()
        },
        ThemeBorderColor(tokens::DIALOG_BORDER),
        Children::spawn((
            Spawn(dialog_heading_copy(title, description)),
            SpawnWith(move |header: &mut bevy::ecs::hierarchy::ChildSpawner| {
                if let Some((label, icon)) = close_button {
                    header.spawn(crate::design_system::dialog_close_button(label, icon));
                }
            }),
        )),
    )
}

/// 构建内容区域 Bundle
///
/// 垂直布局，子项间距 16px，内边距 24px。
fn body_bundle<Body: SpawnableList<ChildOf> + Send + Sync + 'static>(body_builder: Body) -> impl Bundle {
    (
        Name::new("DialogBody"),
        DialogBody,
        Node {
            row_gap: Val::Px(16.0),
            padding: UiRect::all(Val::Px(24.0)),
            ..body_node()
        },
        crate::controls::EnhancedScroll,
        ScrollPosition::default(),
        Children::spawn(body_builder),
    )
}

/// 构建底部操作栏 Bundle
///
/// 水平布局，按钮右对齐，间距 12px，顶部带分割线。
fn footer_bundle<C: SpawnableList<ChildOf> + Send + Sync + 'static>(footer: C) -> impl Bundle {
    (
        Name::new("DialogFooter"),
        DialogFooter,
        Node {
            row_gap: Val::Px(12.0),
            column_gap: Val::Px(12.0),
            padding: UiRect::axes(Val::Px(24.0), Val::Px(16.0)),
            border: UiRect::top(Val::Px(1.0)),
            ..footer_node()
        },
        ThemeBorderColor(tokens::DIALOG_BORDER),
        Children::spawn(footer),
    )
}

// ─── 公开 API ────────────────────────────────────────────

/// 在指定父节点下创建对话框（无底部操作栏）
///
/// 这是 [`spawn_dialog_with_footer`] 的简化版本，适用于只需要标题和内容的场景。
///
/// # 参数
/// * `commands`    — Bevy Commands
/// * `parent`      — 挂载对话框的父实体
/// * `title`       — 标题栏文字
/// * `width`       — 弹窗宽度（px）
/// * `close_button`  — 关闭按钮的可访问名称和 SVG 图标
/// * `body`        — 内容区域子组件
pub fn spawn_dialog(
    commands: &mut Commands,
    parent: Entity,
    title: &str,
    width: f32,
    close_button: (String, UiSvg),
    body: impl SpawnableList<ChildOf> + Send + Sync + 'static,
) {
    spawn_dialog_with_footer_at_z(commands, parent, title, width, close_button, body, None::<()>, 100);
}

/// 在指定父节点下创建带底部操作栏的对话框
///
/// 所有颜色通过 ThemeToken 驱动，无需手动传入 `&UiTheme`。
///
/// # 参数
/// * `commands`       — Bevy Commands
/// * `parent`         — 挂载对话框的父实体
/// * `title`          — 标题栏文字
/// * `width`          — 弹窗宽度（px）
/// * `close_button`     — 关闭按钮的可访问名称和 SVG 图标
/// * `body_builder`   — 内容区域构建闭包
/// * `footer_builder` — 底部操作栏构建闭包（`None` 则不创建）
///
/// # 层级结构
/// 函数会在 `parent` 下依次创建：
/// 遮罩层 → 弹窗容器 → 标题栏 / 内容区域 / 底部操作栏
pub fn spawn_dialog_with_footer<Body, Footer>(
    commands: &mut Commands,
    parent: Entity,
    title: &str,
    width: f32,
    close_button: (String, UiSvg),
    body: Body,
    footer: Option<Footer>,
) where
    Body: SpawnableList<ChildOf> + Send + Sync + 'static,
    Footer: SpawnableList<ChildOf> + Send + Sync + 'static,
{
    spawn_dialog_with_footer_at_z(commands, parent, title, width, close_button, body, footer, 100);
}

/// A standard form dialog with a description placed below its title.
pub fn spawn_form_dialog<Body, Footer>(
    commands: &mut Commands,
    parent: Entity,
    title: &str,
    description: String,
    width: f32,
    close_button: impl Into<Option<(String, UiSvg)>>,
    body: Body,
    footer: Footer,
) where
    Body: SpawnableList<ChildOf> + Send + Sync + 'static,
    Footer: SpawnableList<ChildOf> + Send + Sync + 'static,
{
    mount_dialog(
        commands,
        parent,
        title,
        Some(description),
        width,
        close_button.into(),
        body,
        Some(footer),
        100,
    );
}

/// Next visual layer for a dialog opened above the current dialog.
pub fn next_dialog_z(overlays: &Query<&GlobalZIndex, With<DialogOverlay>>) -> i32 {
    overlays.iter().map(|z| z.0).max().unwrap_or(99).saturating_add(1)
}

/// Reuse the standard dialog above an existing detail, with targeted close semantics.
pub fn spawn_dialog_with_footer_at_z<Body, Footer>(
    commands: &mut Commands,
    parent: Entity,
    title: &str,
    width: f32,
    close_button: (String, UiSvg),
    body: Body,
    footer: Option<Footer>,
    z_index: i32,
) where
    Body: SpawnableList<ChildOf> + Send + Sync + 'static,
    Footer: SpawnableList<ChildOf> + Send + Sync + 'static,
{
    mount_dialog(
        commands,
        parent,
        title,
        None,
        width,
        Some(close_button),
        body,
        footer,
        z_index,
    );
}

fn mount_dialog<Body, Footer>(
    commands: &mut Commands,
    parent: Entity,
    title: &str,
    description: Option<String>,
    width: f32,
    close_button: Option<(String, UiSvg)>,
    body: Body,
    footer: Option<Footer>,
    z_index: i32,
) where
    Body: SpawnableList<ChildOf> + Send + Sync + 'static,
    Footer: SpawnableList<ChildOf> + Send + Sync + 'static,
{
    let root = commands
        .spawn((dialog_overlay_bundle(), ChildOf(parent)))
        .insert(GlobalZIndex(z_index))
        .id();
    let dialog = commands.spawn((container_bundle(width), ChildOf(root))).id();
    mount_dialog_contents(
        commands,
        root,
        dialog,
        header_bundle(title.to_owned(), description, close_button),
        body_bundle(body),
        footer.map(footer_bundle),
    );
}

// Standard and task dialogs differ in size and contents. They use the
// same slots, skin and native overlay registration.
fn mount_dialog_contents(
    commands: &mut Commands,
    root: Entity,
    dialog: Entity,
    header: impl Bundle,
    body: impl Bundle,
    footer: Option<impl Bundle>,
) -> (Entity, Entity, Option<Entity>) {
    let header = commands.spawn((header, ChildOf(dialog))).id();
    let body = commands.spawn((body, ChildOf(dialog))).id();
    let footer = footer.map(|footer| commands.spawn((footer, ChildOf(dialog))).id());
    use crate::design_system::{DialogShell, ModalFocusScope, ModalParts};
    use bevy_flair::prelude::ClassList;

    commands.entity(root).insert((
        ModalFocusScope,
        ModalParts { dialog },
        ClassList::new("ly-standard-dialog-overlay"),
    ));
    commands.entity(dialog).insert(ClassList::new("ly-standard-dialog"));
    commands
        .entity(header)
        .insert(ClassList::new("ly-standard-dialog-header"));
    commands.entity(body).insert(ClassList::new("ly-standard-dialog-body"));
    if let Some(footer) = footer {
        commands
            .entity(footer)
            .insert(ClassList::new("ly-standard-dialog-footer"));
        commands.entity(dialog).insert(DialogShell { header, body, footer });
    }
    (header, body, footer)
}

/// Open an ordinary dialog whose caller fills the standard slots in stages.
pub fn spawn_dialog_slots(
    commands: &mut Commands,
    parent: Entity,
    width: f32,
) -> (Entity, Entity, crate::design_system::DialogShell) {
    use crate::design_system::DialogShell;

    let root = commands.spawn((dialog_overlay_bundle(), ChildOf(parent))).id();
    let panel = commands.spawn((container_bundle(width), ChildOf(root))).id();
    let (header, body, footer) = mount_dialog_contents(
        commands,
        root,
        panel,
        (DialogHeader, header_node()),
        (
            DialogBody,
            body_node(),
            crate::EnhancedScroll,
            ScrollPosition::default(),
        ),
        Some((DialogFooter, footer_node())),
    );
    let slots = DialogShell {
        header,
        body,
        footer: footer.expect("dialog has a footer slot"),
    };
    (root, panel, slots)
}

/// The same dialog slots with the application's adaptive task-window geometry.
pub fn spawn_task_dialog_slots(
    commands: &mut Commands,
    parent: Entity,
    width: f32,
    height: f32,
) -> (Entity, Entity, crate::design_system::DialogShell) {
    let (root, panel, slots) = spawn_dialog_slots(commands, parent, width);
    commands.entity(root).insert(TaskDialogSurface);
    commands.entity(panel).insert(TaskDialogPanel {
        desktop_width: width,
        desktop_height: height,
    });
    (root, panel, slots)
}

// ─── 表单辅助 ────────────────────────────────────────────

/// Task variant using the standard DialogBody as the single scrolling region.
pub fn spawn_task_dialog_with_footer<Body, Footer>(
    commands: &mut Commands,
    parent: Entity,
    title: &str,
    width: f32,
    height: f32,
    close_button: (String, UiSvg),
    body: Body,
    footer: Footer,
) -> Entity
where
    Body: SpawnableList<ChildOf> + Send + Sync + 'static,
    Footer: SpawnableList<ChildOf> + Send + Sync + 'static,
{
    let root = commands
        .spawn((dialog_overlay_bundle(), TaskDialogSurface, ChildOf(parent)))
        .id();
    let dialog = commands
        .spawn((task_dialog_panel_bundle(width, height), ChildOf(root)))
        .id();
    mount_dialog_contents(
        commands,
        root,
        dialog,
        header_bundle(title.to_owned(), None, Some(close_button)),
        body_bundle(body),
        Some(footer_bundle(footer)),
    );
    root
}

/// 创建对话框表单字段
///
/// 垂直布局：上方为 14px 字段名，下方为输入控件。
///
/// # 参数
/// * `label` — 字段标签文字
/// * `input` — 输入控件 Bundle（如 `dialog_input(props)` 或 `design_system::search_field(props, icon)`）
///
/// # 使用示例
/// ```ignore
/// body.spawn(dialog_field("歌单名称", dialog_input(props)));
/// ```
pub fn dialog_field(label: &str, input: impl Bundle) -> impl Bundle {
    (
        dialog_field_group(8.0),
        children![dialog_field_label(label.to_owned()), input],
    )
}

/// 自定义字段也复用相同的列布局和响应式操作按钮。
pub fn dialog_field_group(gap: f32) -> impl Bundle {
    (
        Name::new("DialogField"),
        bevy_flair::prelude::ClassList::new("ly-dialog-field"),
        Node {
            flex_direction: FlexDirection::Column,
            row_gap: Val::Px(gap),
            ..Default::default()
        },
    )
}

/// 组合字段（如图片选择）与普通表单共享同一套标题。
pub fn dialog_field_label(label: String) -> impl Bundle {
    (
        Node::default(),
        ThemeFontColor(tokens::TEXT_PRIMARY),
        children![(
            Text::new(label),
            bevy_flair::prelude::ClassList::new("ly-dialog-field-label"),
            ui_text_font(FontSize::Px(14.0)).with_font_weight(FontWeight::MEDIUM),
        )],
    )
}

/// 编辑器决定采用普通字段还是紧凑的多行说明排版，业务只提供标记和交互。
pub fn dialog_field_with_hint(
    label: String,
    hint: String,
    props: crate::TextInputProps,
    bindings: impl Bundle,
) -> impl Bundle {
    let (gap, line_height) = if props.multiline { (6., 20. / 14.) } else { (8., 1.65) };
    (
        dialog_field_group(gap),
        children![
            dialog_field_label(label),
            (crate::dialog_input(props), bindings),
            (
                Text::new(hint),
                bevy_flair::prelude::ClassList::new("ly-dialog-field-hint"),
                ui_text_font(FontSize::Px(13.0)),
                bevy::text::LineHeight::RelativeToFont(line_height),
                ThemeFontColor(tokens::TEXT_SECONDARY),
            ),
        ],
    )
}

/// 校验不通过时标出输入框。保存失败只在原位置提示，保留输入与当前焦点。
pub enum FieldError {
    Invalid(String),
    SaveFailed(String),
}

#[derive(Component)]
struct FieldErrorText(Entity);

/// 用户提交了不合法的值，保留草稿并回到当前字段修正。
pub fn reject_input(input: Entity, message: String) -> impl FnOnce(&mut World) {
    move |world| set_field_error(world, input, Some(FieldError::Invalid(message)))
}

/// 只在报错时创建字段内的反馈，放在原有说明之后。直接替换输入值的调用方可显式清除。
pub fn set_field_error(world: &mut World, input: Entity, error: Option<FieldError>) {
    let Some(parent) = world.get::<ChildOf>(input).map(ChildOf::parent) else {
        return;
    };
    let existing = world.get::<FieldErrorText>(input).map(|text| text.0);
    if existing.is_none() && error.is_none() {
        return;
    }
    let invalid = matches!(error, Some(FieldError::Invalid(_)));
    if let Some(mut classes) = world.get_mut::<bevy_flair::prelude::ClassList>(input) {
        crate::design_system::set_class(&mut classes, "is-invalid", invalid);
    }
    if let Some(mut node) = world.get_mut::<bevy::a11y::AccessibilityNode>(input) {
        if invalid {
            node.set_invalid(accesskit::Invalid::True);
        } else {
            node.clear_invalid();
        }
    }
    let Some(FieldError::Invalid(message) | FieldError::SaveFailed(message)) = error else {
        if let Some(text) = existing {
            world.entity_mut(input).remove::<FieldErrorText>();
            world.despawn(text);
        }
        return;
    };
    if invalid && let Some(mut focus) = world.get_resource_mut::<bevy::input_focus::InputFocus>() {
        focus.set(input, bevy::input_focus::FocusCause::Pressed);
    }
    if let Some(mut text) = existing.and_then(|id| world.get_mut::<Text>(id)) {
        text.0 = message;
    } else {
        let text = world
            .spawn((
                ChildOf(parent),
                Text::new(message),
                bevy::text::LineHeight::Px(20.0),
                ui_text_font(13.0),
                ThemeTextColor(tokens::COLOR_DANGER),
                bevy::a11y::AccessibilityNode(accesskit::Node::new(accesskit::Role::Alert)),
            ))
            .id();
        world.entity_mut(input).insert(FieldErrorText(text));
    }
}

fn clear_edited_field_error(
    event: On<crate::TextInputEdited>,
    errors: Query<(), With<FieldErrorText>>,
    mut commands: Commands,
) {
    let input = event.entity;
    if errors.contains(input) {
        commands.queue(move |world: &mut World| set_field_error(world, input, None));
    }
}

// ─── 内部系统（Observer） ────────────────────────────────

/// 处理遮罩层点击关闭
///
/// 点击遮罩层（而非弹窗容器）时，仅请求关闭该窗口。
fn overlay_click_close(
    ev: On<Activate>,
    overlays: Query<Entity, With<DialogOverlay>>,
    containers: Query<Entity, With<DialogContainer>>,
    mut commands: Commands,
) {
    let entity = ev.entity;
    // 仅当点击的是遮罩层本身（非容器区域）时才关闭
    if overlays.contains(entity) && !containers.contains(entity) {
        commands.trigger(RequestDialogClose { entity });
    }
}

/// 阻止容器内的 Pointer 事件冒泡到遮罩层
///
/// PointerPress、PointerClick、PointerRelease 通过 ChildOf 层级自动向上传播。
/// 如果不阻止，在容器内非 Button 区域点击时，事件会传播到 DialogOverlay（它是 Button），
/// 导致遮罩层被激活、对话框意外关闭。
fn container_block_press(mut ev: On<PointerPress>, containers: Query<(), With<DialogContainer>>) {
    if containers.contains(ev.entity) {
        ev.propagate(false);
    }
}

fn container_block_click(mut ev: On<PointerClick>, containers: Query<(), With<DialogContainer>>) {
    if containers.contains(ev.entity) {
        ev.propagate(false);
    }
}

fn container_block_release(mut ev: On<PointerRelease>, containers: Query<(), With<DialogContainer>>) {
    if containers.contains(ev.entity) {
        ev.propagate(false);
    }
}

fn handle_targeted_close(
    mut ev: On<RequestDialogClose>,
    overlays: Query<Option<&ManagedDialogClose>, With<DialogOverlay>>,
    mut commands: Commands,
) {
    if let Ok(managed) = overlays.get(ev.entity) {
        ev.propagate(false);
        if managed.is_none() {
            commands.entity(ev.entity).despawn();
        }
    }
}

// ─── 插件注册 ────────────────────────────────────────────

/// 对话框插件
///
/// 注册遮罩点击关闭、容器指针事件拦截和 [`RequestDialogClose`] 事件处理的 Observer。
pub struct DialogPlugin;

impl Plugin for DialogPlugin {
    fn build(&self, app: &mut App) {
        app.add_observer(overlay_click_close)
            .add_observer(container_block_press)
            .add_observer(container_block_click)
            .add_observer(container_block_release)
            .add_observer(handle_targeted_close)
            .add_observer(clear_edited_field_error);
    }
}

#[cfg(test)]
mod tests {
    use bevy::{
        ecs::{spawn::Spawn, system::RunSystemOnce},
        ui::FlexWrap,
    };

    use super::*;

    #[test]
    fn heading_keeps_muted_description_on_mount_and_theme_change() {
        use crate::{ThemeId, ThemePlugin, UiTheme};
        use bevy::{app::HierarchyPropagatePlugin, prelude::*};
        let mut app = App::new();
        app.insert_resource(UiTheme::from_id(ThemeId::LightFlat))
            .add_plugins((ThemePlugin, HierarchyPropagatePlugin::<TextColor>::new(PostUpdate)));
        app.world_mut()
            .spawn(dialog_heading_copy("Title".into(), Some("Details".into())));
        let mut labels = app.world_mut().query::<(&Text, &TextColor)>();
        for id in [ThemeId::LightFlat, ThemeId::DarkFlat] {
            app.insert_resource(UiTheme::from_id(id));
            app.update();
            for (copy, token) in [("Title", tokens::TEXT_PRIMARY), ("Details", tokens::TEXT_MUTED)] {
                let (_, color) = labels.iter(app.world()).find(|(text, _)| text.0 == copy).unwrap();
                assert_eq!(
                    color.0,
                    app.world().resource::<UiTheme>().color(&token),
                    "{id:?} {copy}"
                );
            }
        }
    }

    #[test]
    fn close_request_from_child_header_only_closes_its_own_dialog() {
        let mut app = App::new();
        app.add_plugins(DialogPlugin);
        let parent = app.world_mut().spawn(dialog_overlay_bundle()).id();
        let child = app.world_mut().spawn(dialog_overlay_bundle()).id();
        let header_button = app.world_mut().spawn(ChildOf(child)).id();
        app.update();
        app.world_mut().trigger(RequestDialogClose { entity: header_button });
        app.update();
        assert!(app.world().get_entity(child).is_err());
        assert!(app.world().get_entity(parent).is_ok());
    }

    #[test]
    fn nested_dialog_is_above_and_closes_without_closing_parent() {
        let mut app = App::new();
        app.add_plugins(DialogPlugin);
        app.world_mut()
            .run_system_once(|mut commands: Commands| {
                let layer = commands.spawn(Node::default()).id();
                spawn_dialog(
                    &mut commands,
                    layer,
                    "Parent",
                    520.0,
                    ("Close".to_owned(), UiSvg::default()),
                    Spawn(()),
                );
                spawn_dialog_with_footer_at_z(
                    &mut commands,
                    layer,
                    "Child",
                    520.0,
                    ("Close".to_owned(), UiSvg::default()),
                    Spawn(()),
                    None::<()>,
                    101,
                );
            })
            .unwrap();
        let overlays = app
            .world_mut()
            .query_filtered::<(Entity, &GlobalZIndex), With<DialogOverlay>>()
            .iter(app.world())
            .map(|(entity, index)| (entity, index.0))
            .collect::<Vec<_>>();
        let parent = overlays.iter().find(|(_, index)| *index == 100).unwrap().0;
        let child = overlays.iter().find(|(_, index)| *index == 101).unwrap().0;
        let layer = app.world().get::<ChildOf>(child).unwrap().parent();
        app.world_mut()
            .run_system_once(
                move |mut commands: Commands, overlays: Query<&GlobalZIndex, With<DialogOverlay>>| {
                    let z = next_dialog_z(&overlays);
                    spawn_dialog_with_footer_at_z(
                        &mut commands,
                        layer,
                        "Picker",
                        520.0,
                        ("Close".to_owned(), UiSvg::default()),
                        Spawn(()),
                        None::<()>,
                        z,
                    );
                },
            )
            .unwrap();
        let top = app
            .world_mut()
            .query_filtered::<(Entity, &GlobalZIndex), With<DialogOverlay>>()
            .iter(app.world())
            .find(|(_, z)| z.0 == 102)
            .unwrap()
            .0;
        let close = app
            .world_mut()
            .run_system_once(
                move |children: Query<&Children>, buttons: Query<&bevy::a11y::AccessibilityNode, With<Button>>| {
                    children
                        .iter_descendants(top)
                        .find(|&id| buttons.get(id).is_ok_and(|node| node.0.label() == Some("Close")))
                },
            )
            .unwrap()
            .expect("the top dialog exposes a named close action");
        app.world_mut().trigger(bevy::ui_widgets::Activate { entity: close });
        app.update();
        assert!(app.world().get_entity(top).is_err());
        assert!(app.world().get_entity(child).is_ok());
        app.world_mut().trigger(RequestDialogClose { entity: child });
        app.update();
        assert!(app.world().get_entity(child).is_err());
        assert!(app.world().get_entity(parent).is_ok());
    }

    #[test]
    fn dialog_node_bundles_use_responsive_layout_constraints() {
        let mut app = App::new();
        let container = app.world_mut().spawn(container_bundle(520.0)).id();
        let body = app.world_mut().spawn(body_bundle(Spawn(()))).id();
        let footer = app.world_mut().spawn(footer_bundle(Spawn(()))).id();

        let container_node = app.world().get::<Node>(container).expect("container node");
        let body_node = app.world().get::<Node>(body).expect("body node");
        let footer_node = app.world().get::<Node>(footer).expect("footer node");

        assert_eq!(container_node.max_width, Val::Percent(92.0));
        assert_eq!(body_node.overflow, Overflow::scroll_y());
        assert_eq!(footer_node.flex_wrap, FlexWrap::Wrap);
    }
}
