//! 主题系统
//!
//! 基于 bevy_feathers 的 ThemeToken 模式实现。
//! ThemeToken 是 SmolStr-based 设计令牌，通过 HashMap 查找颜色。
//! 组件使用 ThemeBackgroundColor / ThemeBorderColor / ThemeFontColor 声明式绑定令牌，
//! 系统自动将令牌解析为实际颜色并应用到实体。
//!
//! # ThemeFontColor + ThemedText 使用规则
//!
//! `ThemeFontColor` 利用 Bevy `Propagate` 机制向下传播 `TextColor`，
//! 因自身携带 `PropagateOver::<TextColor>`，**不会**将颜色应用到自身所在节点。
//!
//! 正确用法：
//! - **父节点**添加 `ThemeFontColor(token)` —— 作为颜色传播源
//! - **子节点**（文字 `Text` / SVG 图标）添加 `ThemedText` —— 标记接收传播的 `TextColor`
//!
//! ```ignore
//! // ✅ 正确：父容器传播，子节点接收
//! (
//!     ThemeFontColor(tokens::TEXT_MUTED),
//!     children![
//!         (svgs.search(), Node { width: px(14), height: px(14), ..default() }, ThemedText),
//!         (Text::new("搜索..."), ui_text_font(14.0), ThemedText),
//!     ],
//! )
//!
//! // ❌ 错误：ThemeFontColor 放在叶子节点上，颜色不会生效
//! (ThemeFontColor(token), Text::new("text")) // Text 不会被着色
//! ```

use std::fmt::Display;

use bevy::{
    app::{App, Plugin, Propagate, PropagateOver, Update},
    color::Color,
    ecs::{
        component::Component,
        entity::Entity,
        lifecycle::Insert,
        observer::On,
        reflect::ReflectComponent,
        resource::Resource,
        schedule::{IntoScheduleConfigs, common_conditions::resource_changed},
        system::{Commands, Query, Res},
    },
    picking::hover::Hovered,
    platform::collections::HashMap,
    prelude::*,
    reflect::{Reflect, prelude::ReflectDefault},
    text::TextColor,
    ui::{BackgroundColor, BorderColor, BoxShadow, ShadowStyle, Val},
};
use bevy_resvg::prelude::{SvgColor, UiSvg};
use smol_str::SmolStr;

// ─── ThemeId ──────────────────────────────────────────────────

/// 主题标识枚举，表示可用的主题种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Reflect)]
pub enum ThemeId {
    DarkFlat,
    #[default]
    LightFlat,
}

impl ThemeId {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::DarkFlat => "DarkFlat",
            Self::LightFlat => "LightFlat",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "DarkFlat" => Some(Self::DarkFlat),
            "LightFlat" | "LightFloat" => Some(Self::LightFlat),
            _ => None,
        }
    }
}

// ─── ThemeToken ───────────────────────────────────────────────

/// 主题令牌（Design Token），最小的主题单元。
///
/// 底层是一个 `SmolStr` 字符串，用于在 `UiTheme` 的 HashMap 中查找颜色值。
/// 约定使用 `"pm.xxx.yyy"` 前缀（pm = 涟音）。
#[derive(Clone, Debug, PartialEq, Eq, Hash, Reflect)]
pub struct ThemeToken(pub SmolStr);

impl ThemeToken {
    /// 从静态字符串创建 ThemeToken（编译期零分配）。
    pub const fn new_static(s: &'static str) -> Self {
        Self(SmolStr::new_static(s))
    }

    /// 从运行时字符串创建 ThemeToken。
    pub fn new(s: &str) -> Self {
        Self(SmolStr::new(s))
    }
}

impl Display for ThemeToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

// ─── ThemeProps ───────────────────────────────────────────────

/// 主题属性集合，存储 ThemeToken → Color 映射。
/// 每套主题对应一个 ThemeProps 实例。
#[derive(Clone, Debug, Default)]
pub struct ThemeProps {
    pub color: HashMap<ThemeToken, Color>,
}

// ─── UiTheme Resource ────────────────────────────────────────

/// 全局 UI 主题 Resource。
///
/// 存储当前激活的主题颜色映射，所有 Theme* 组件从此 Resource 查颜色。
/// 切换主题时替换此 Resource，UI 系统通过 `Changed<UiTheme>` 自动刷新。
#[derive(Resource, Clone, Debug, Default)]
pub struct UiTheme {
    id: ThemeId,
    props: ThemeProps,
}

impl UiTheme {
    /// 从 ThemeProps 创建 UiTheme。
    pub fn new(props: ThemeProps) -> Self {
        Self {
            id: ThemeId::default(),
            props,
        }
    }

    /// 根据 ThemeId 创建对应主题。
    pub fn from_id(id: ThemeId) -> Self {
        let props = match id {
            ThemeId::DarkFlat => crate::dark_theme::create_dark_theme(),
            ThemeId::LightFlat => crate::light_theme::create_light_theme(),
        };
        Self { id, props }
    }

    /// 当前主题 ID。
    pub fn id(&self) -> ThemeId {
        self.id
    }

    /// 查询令牌对应的颜色，未找到时返回品红色（便于调试）。
    pub fn color(&self, token: &ThemeToken) -> Color {
        self.props
            .color
            .get(token)
            .copied()
            .unwrap_or(Color::srgba_u8(255, 0, 255, 255))
    }

    /// 合并额外的 ThemeProps（用于扩展自定义令牌）。
    pub fn merge(&mut self, props: ThemeProps) {
        self.props.color.extend(props.color);
    }

    /// 从指定 ThemeId 解析令牌颜色（用于主题预览等场景）。
    pub fn resolve_from(id: ThemeId, token: &ThemeToken) -> Color {
        let theme = Self::from_id(id);
        theme.color(token)
    }
}

// ─── Theme Components ────────────────────────────────────────

/// 主题背景色组件。
///
/// 绑定一个 ThemeToken，系统自动将其解析为 BackgroundColor。
/// 当令牌值变化时（通过 insert 新的 ThemeBackgroundColor），自动更新对应颜色。
#[derive(Component, Clone, Debug, Reflect)]
#[require(BackgroundColor)]
#[component(immutable)]
#[reflect(Component, Clone)]
pub struct ThemeBackgroundColor(pub ThemeToken);

/// 主题边框色组件。
#[derive(Component, Clone, Debug, Reflect)]
#[require(BorderColor)]
#[component(immutable)]
#[reflect(Component, Clone)]
pub struct ThemeBorderColor(pub ThemeToken);

/// 主题字体色组件（传播源）。
///
/// 放在**父容器节点**上，通过 `Propagate<TextColor>` 向下传播颜色。
/// 自身携带 `PropagateOver::<TextColor>`，因此**不会**给自身节点设置 `TextColor`——
/// 只有子孙节点中带 `ThemedText` 标记的实体会接收到颜色。
///
/// 如需更新颜色，对同一实体重新 insert 新的 `ThemeFontColor` 即可触发 observer 重新传播。
#[derive(Component, Clone, Debug, Reflect)]
#[require(ThemedText, PropagateOver::<TextColor>::default())]
#[component(immutable)]
#[reflect(Component, Clone)]
pub struct ThemeFontColor(pub ThemeToken);

/// 标记组件：标记接收 `ThemeFontColor` 传播颜色的叶子节点。
///
/// 添加到需要应用主题字体色的文字 (`Text`) 和 SVG 图标实体上。
/// 该组件本身**不**携带 `PropagateOver<TextColor>`，因此会正常接收父节点传播下来的 `TextColor`。
#[derive(Component, Default, Clone, Debug, Reflect)]
#[reflect(Component, Clone, Default)]
pub struct ThemedText;

/// 主题文本色组件（叶子节点直接着色，仅小范围使用）。
///
/// 与 `ThemeFontColor` 不同，此组件直接设置自身的 `TextColor`，不通过 Propagate 传播。
/// 用于叶子文本/SVG 实体直接绑定主题颜色令牌。
///
/// ```ignore
/// // 直接给文本/SVG 着色（不需要父子结构）
/// (Text::new("标题"), ThemeTextColor(tokens::TEXT_PRIMARY))
/// (svgs.icon(), ThemeTextColor(tokens::TEXT_MUTED))
/// ```
#[derive(Component, Clone, Debug, Reflect)]
#[require(TextColor)]
#[component(immutable)]
#[reflect(Component, Clone)]
pub struct ThemeTextColor(pub ThemeToken);

/// 主题 hover 背景色组件。
///
/// 声明式绑定两个 ThemeToken：normal 状态和 hover 状态。
/// 需要实体同时拥有 `Hovered` 组件（由 picking 系统维护）。
/// 主题系统会自动根据 `Hovered` 状态选择对应 token 并设置 `BackgroundColor`。
///
/// ```ignore
/// // hover 时背景变为 accent-dim，非 hover 时透明
/// (
///     Button,
///     Hovered::default(),
///     ThemeHoverBackgroundColor::new(tokens::TRANSPARENT, tokens::ACCENT_DIM),
/// )
/// ```
#[derive(Component, Clone, Debug, Reflect)]
#[require(BackgroundColor, Hovered)]
#[reflect(Component, Clone)]
pub struct ThemeHoverBackgroundColor {
    /// 非 hover 状态的背景色令牌
    pub normal: ThemeToken,
    /// hover 状态的背景色令牌
    pub hover: ThemeToken,
}

impl ThemeHoverBackgroundColor {
    /// 创建 hover 背景色组件。
    pub fn new(normal: ThemeToken, hover: ThemeToken) -> Self {
        Self { normal, hover }
    }
}

// ─── Elevation（阴影层级） ───────────────────────────────────

/// 阴影层级，定义元素的"浮动高度"。
///
/// 层级越高，阴影越深越大，视觉上越"浮起"。
/// 实际阴影参数由 `ThemeBoxShadow` observer 根据主题的 `SHADOW_COLOR` 计算。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Reflect)]
pub enum Elevation {
    /// 无阴影
    E0,
    /// 轻微浮起（卡片、输入框）
    E1,
    /// 中等浮起（浮动工具栏、侧边栏）
    E2,
    /// 明显浮起（弹窗、下拉菜单）
    E3,
    /// 高层浮起（对话框）
    E4,
    /// 与浅色和深色界面匹配的柔和浮层阴影。
    SoftOverlay,
}

impl Elevation {
    /// 返回阴影参数 `(y_offset, spread, blur)`，单位 px。
    fn shadow_params(self) -> (f32, f32, f32) {
        match self {
            Elevation::E0 => (0.0, 0.0, 0.0),
            Elevation::E1 => (1.0, 0.0, 4.0),
            Elevation::E2 => (2.0, -1.0, 8.0),
            Elevation::E3 => (4.0, -1.0, 16.0),
            Elevation::E4 => (8.0, -2.0, 24.0),
            Elevation::SoftOverlay => (8.0, 0.0, 60.0),
        }
    }

    /// 根据层级和阴影颜色生成 BoxShadow。
    pub fn to_box_shadow(self, shadow_color: Color) -> BoxShadow {
        let (y, spread, blur) = self.shadow_params();
        if blur == 0.0 && spread == 0.0 {
            return BoxShadow(Vec::new());
        }
        // 使用两层阴影模拟更自然的效果
        BoxShadow(vec![
            // 主阴影
            ShadowStyle {
                color: shadow_color,
                x_offset: Val::Px(0.0),
                y_offset: Val::Px(y),
                spread_radius: Val::Px(spread),
                blur_radius: Val::Px(blur),
            },
            // 微小环绕阴影（增加立体感）
            ShadowStyle {
                color: shadow_color.with_alpha(shadow_color.alpha() * 0.5),
                x_offset: Val::Px(0.0),
                y_offset: Val::Px(0.0),
                spread_radius: Val::Px(0.0),
                blur_radius: Val::Px(blur * 0.25),
            },
        ])
    }
}

/// 主题阴影组件。
///
/// 绑定一个 `Elevation` 层级，系统根据主题的 `SHADOW_COLOR` 令牌
/// 自动生成对应的 `BoxShadow`。
///
/// ```ignore
/// // 给卡片添加 E1 层级阴影
/// (
///     ThemeBoxShadow(Elevation::E1),
///     ThemeBackgroundColor(tokens::BG_CARD),
///     // ...
/// )
/// ```
#[derive(Component, Clone, Debug, Reflect)]
#[require(BoxShadow)]
#[component(immutable)]
#[reflect(Component, Clone)]
pub struct ThemeBoxShadow(pub Elevation);

// ─── Observer 函数 ───────────────────────────────────────────

/// 当 ThemeBackgroundColor 被 insert 时，解析令牌并设置 BackgroundColor。
pub(crate) fn on_changed_background(
    trigger: On<Insert<ThemeBackgroundColor>>,
    mut q_theme_bg: Query<(&mut BackgroundColor, &ThemeBackgroundColor)>,
    theme: Res<UiTheme>,
) {
    if let Ok((mut bg, theme_bg)) = q_theme_bg.get_mut(trigger.entity) {
        bg.0 = theme.color(&theme_bg.0);
    }
}

/// 当 ThemeBorderColor 被 insert 时，解析令牌并设置 BorderColor。
pub(crate) fn on_changed_border(
    trigger: On<Insert<ThemeBorderColor>>,
    mut q_theme_border: Query<(&mut BorderColor, &ThemeBorderColor)>,
    theme: Res<UiTheme>,
) {
    if let Ok((mut border, theme_border)) = q_theme_border.get_mut(trigger.entity) {
        border.set_all(theme.color(&theme_border.0));
    }
}

/// 当 ThemeFontColor 被 insert 时，解析令牌并通过 Propagate 传播 TextColor。
pub(crate) fn on_changed_font_color(
    trigger: On<Insert<ThemeFontColor>>,
    q_theme_font: Query<&ThemeFontColor>,
    theme: Res<UiTheme>,
    mut commands: Commands,
) {
    let entity = trigger.entity;
    if let Ok(theme_font) = q_theme_font.get(entity) {
        let color = theme.color(&theme_font.0);
        commands.entity(entity).insert(Propagate(TextColor(color)));
    }
}

/// 当 ThemeTextColor 被 insert 时，直接设置 TextColor。
pub(crate) fn on_changed_text_color(
    trigger: On<Insert<ThemeTextColor>>,
    mut q: Query<(&mut TextColor, &ThemeTextColor, Has<UiSvg>, Option<&mut SvgColor>)>,
    theme: Res<UiTheme>,
) {
    if let Ok((mut tc, theme_tc, has_svg, maybe_svg_color)) = q.get_mut(trigger.entity) {
        let color = theme.color(&theme_tc.0);
        tc.0 = color;
        if has_svg && let Some(mut svg_color) = maybe_svg_color {
            svg_color.0 = color;
        }
    }
}

/// 当 ThemeHoverBackgroundColor 被 insert 时，根据当前 Hovered 状态设置背景色。
pub(crate) fn on_changed_hover_bg(
    trigger: On<Insert<ThemeHoverBackgroundColor>>,
    mut q: Query<(&mut BackgroundColor, &ThemeHoverBackgroundColor, &Hovered)>,
    theme: Res<UiTheme>,
) {
    if let Ok((mut bg, hover_bg, hovered)) = q.get_mut(trigger.entity) {
        let token = if hovered.0 { &hover_bg.hover } else { &hover_bg.normal };
        bg.0 = theme.color(token);
    }
}

fn resolve_box_shadow(elevation: Elevation, theme: &UiTheme) -> BoxShadow {
    if elevation != Elevation::SoftOverlay {
        return elevation.to_box_shadow(theme.color(&crate::tokens::SHADOW_COLOR));
    }
    let layer = |color, y, blur| ShadowStyle {
        color,
        x_offset: Val::ZERO,
        y_offset: Val::Px(y),
        spread_radius: Val::ZERO,
        blur_radius: Val::Px(blur),
    };
    match theme.id() {
        ThemeId::DarkFlat => BoxShadow(vec![layer(Color::srgba_u8(0, 0, 0, 71), 8.0, 60.0)]),
        ThemeId::LightFlat => BoxShadow(vec![
            layer(Color::srgba_u8(25, 45, 53, 10), 4.0, 12.0),
            layer(Color::srgba_u8(25, 45, 53, 36), 20.0, 64.0),
        ]),
    }
}

/// 当 ThemeBoxShadow 被 insert 时，解析层级生成 BoxShadow。
pub(crate) fn on_changed_box_shadow(
    trigger: On<Insert<ThemeBoxShadow>>,
    mut q: Query<(&mut BoxShadow, &ThemeBoxShadow)>,
    theme: Res<UiTheme>,
) {
    if let Ok((mut shadow, theme_shadow)) = q.get_mut(trigger.entity) {
        *shadow = resolve_box_shadow(theme_shadow.0, &theme);
    }
}

/// 当 Hovered 状态变化且实体带有 ThemeHoverBackgroundColor 时，更新背景色。
pub(crate) fn hover_bg_system(
    mut q: Query<(&mut BackgroundColor, &ThemeHoverBackgroundColor, &Hovered), Changed<Hovered>>,
    theme: Res<UiTheme>,
) {
    for (mut bg, hover_bg, hovered) in q.iter_mut() {
        let token = if hovered.0 { &hover_bg.hover } else { &hover_bg.normal };
        bg.0 = theme.color(token);
    }
}

/// 当 UiTheme 变化时，批量刷新所有 Theme* 组件。
pub(crate) fn update_theme(
    theme: Res<UiTheme>,
    mut q_bg: Query<(&mut BackgroundColor, &ThemeBackgroundColor)>,
    mut q_border: Query<(&mut BorderColor, &ThemeBorderColor)>,
    q_font: Query<(Entity, &ThemeFontColor)>,
    mut q_text_color: Query<(
        Entity,
        &mut TextColor,
        &ThemeTextColor,
        Has<UiSvg>,
        Option<&mut SvgColor>,
    )>,
    mut q_hover_bg: Query<(&mut BackgroundColor, &ThemeHoverBackgroundColor, &Hovered), Without<ThemeBackgroundColor>>,
    mut q_shadow: Query<(&mut BoxShadow, &ThemeBoxShadow)>,
    mut commands: Commands,
) {
    info!("UiTheme changed, updating themed entities...");
    for (mut bg, theme_bg) in q_bg.iter_mut() {
        bg.0 = theme.color(&theme_bg.0);
    }

    for (mut border, theme_border) in q_border.iter_mut() {
        border.set_all(theme.color(&theme_border.0));
    }

    for (entity, theme_font) in q_font.iter() {
        let color = theme.color(&theme_font.0);
        commands.entity(entity).insert(Propagate(TextColor(color)));
    }

    for (_entity, mut tc, theme_tc, has_svg, maybe_svg_color) in q_text_color.iter_mut() {
        let color = theme.color(&theme_tc.0);
        tc.0 = color;
        if has_svg && let Some(mut svg_color) = maybe_svg_color {
            svg_color.0 = color;
        }
    }

    for (mut bg, hover_bg, hovered) in q_hover_bg.iter_mut() {
        let token = if hovered.0 { &hover_bg.hover } else { &hover_bg.normal };
        bg.0 = theme.color(token);
    }

    for (mut shadow, theme_shadow) in q_shadow.iter_mut() {
        *shadow = resolve_box_shadow(theme_shadow.0, &theme);
    }
}

// ─── ThemePlugin ─────────────────────────────────────────────

/// 主题系统插件，注册 Observer 和 System。
pub struct ThemePlugin;

impl Plugin for ThemePlugin {
    fn build(&self, app: &mut App) {
        app.add_observer(on_changed_background)
            .add_observer(on_changed_border)
            .add_observer(on_changed_font_color)
            .add_observer(on_changed_text_color)
            .add_observer(on_changed_hover_bg)
            .add_observer(on_changed_box_shadow)
            .add_systems(
                Update,
                (update_theme.run_if(resource_changed::<UiTheme>), hover_bg_system),
            );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tokens;

    fn assert_theme_color(theme: &UiTheme, token: &ThemeToken, expected: Color) {
        assert_eq!(theme.color(token), expected);
    }

    fn relative_luminance(color: Color) -> f32 {
        let srgb = color.to_srgba();
        0.2126 * linear_channel(srgb.red) + 0.7152 * linear_channel(srgb.green) + 0.0722 * linear_channel(srgb.blue)
    }

    fn linear_channel(value: f32) -> f32 {
        if value <= 0.04045 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    }

    fn contrast_ratio(foreground: Color, background: Color) -> f32 {
        let foreground_luminance = relative_luminance(foreground);
        let background_luminance = relative_luminance(background);
        let lighter = foreground_luminance.max(background_luminance);
        let darker = foreground_luminance.min(background_luminance);
        (lighter + 0.05) / (darker + 0.05)
    }

    fn assert_theme_contrast_at_least(
        theme: &UiTheme,
        foreground_token: &ThemeToken,
        background_token: &ThemeToken,
        minimum: f32,
    ) {
        let ratio = contrast_ratio(theme.color(foreground_token), theme.color(background_token));
        assert!(
            ratio >= minimum,
            "{foreground_token} on {background_token} contrast ratio {ratio:.2} is below required {minimum:.2}"
        );
    }

    #[test]
    fn ordinary_theme_resolves_core_tokens() {
        let light = UiTheme::from_id(ThemeId::LightFlat);
        assert_theme_color(&light, &tokens::WINDOW_BG, Color::srgba_u8(247, 247, 248, 255));
        assert_theme_color(&light, &tokens::DIALOG_BG, Color::srgba_u8(255, 255, 255, 255));
        assert_theme_color(&light, &tokens::ACCENT, Color::srgba_u8(0x33, 0x33, 0x38, 255));
        assert_theme_color(&light, &tokens::TEXT_ON_ACCENT, Color::srgba_u8(0xff, 0xff, 0xff, 255));
        assert_theme_color(
            &light,
            &tokens::BADGE_BG_PRIMARY,
            Color::srgba_u8(0x33, 0x33, 0x38, 255),
        );
        assert_theme_color(
            &light,
            &tokens::BADGE_TEXT_ON_COLOR,
            Color::srgba_u8(0xff, 0xff, 0xff, 255),
        );
        assert_theme_color(&light, &tokens::TOAST_TEXT, Color::srgba_u8(0xff, 0xff, 0xff, 255));
        assert_theme_color(&light, &tokens::ORDINARY_DANGER, Color::srgb_u8(0xa2, 0x21, 0x32));

        let dark = UiTheme::from_id(ThemeId::DarkFlat);
        assert_theme_color(&dark, &tokens::WINDOW_BG, Color::srgba_u8(25, 25, 27, 255));
        assert_theme_color(&dark, &tokens::DIALOG_BG, Color::srgba_u8(35, 35, 37, 255));
        assert_theme_color(&dark, &tokens::ACCENT, Color::srgba_u8(0xd3, 0xd3, 0xdb, 255));
        assert_theme_color(&dark, &tokens::TEXT_ON_ACCENT, Color::srgba_u8(0x20, 0x20, 0x22, 255));
        assert_theme_color(&dark, &tokens::BADGE_BG_PRIMARY, Color::srgba_u8(0xd3, 0xd3, 0xdb, 255));
        assert_theme_color(
            &dark,
            &tokens::BADGE_TEXT_ON_COLOR,
            Color::srgba_u8(0x20, 0x20, 0x22, 255),
        );
        assert_theme_color(&dark, &tokens::TOAST_TEXT, Color::srgba_u8(0x20, 0x20, 0x22, 255));
        assert_theme_color(&dark, &tokens::ORDINARY_DANGER, Color::srgb_u8(0xff, 0xb0, 0xb3));
    }

    #[test]
    fn ordinary_theme_dark_colored_surface_text_tokens_stay_accessible() {
        let dark = UiTheme::from_id(ThemeId::DarkFlat);
        let shared_text_cases = [
            (&tokens::BADGE_TEXT_ON_COLOR, &tokens::BADGE_BG_PRIMARY),
            (&tokens::BADGE_TEXT_ON_COLOR, &tokens::BADGE_BG_INFO),
            (&tokens::BADGE_TEXT_ON_COLOR, &tokens::BADGE_BG_SUCCESS),
            (&tokens::BADGE_TEXT_ON_COLOR, &tokens::BADGE_BG_DANGER),
            (&tokens::TOAST_TEXT, &tokens::TOAST_BG_INFO),
            (&tokens::TOAST_TEXT, &tokens::TOAST_BG_SUCCESS),
            (&tokens::TOAST_TEXT, &tokens::TOAST_BG_DANGER),
        ];

        for (text_token, background_token) in shared_text_cases {
            assert_theme_contrast_at_least(&dark, text_token, background_token, 4.5);
        }

        assert_theme_contrast_at_least(&dark, &tokens::BADGE_TEXT_WARNING, &tokens::BADGE_BG_WARNING, 4.5);
        assert_theme_contrast_at_least(&dark, &tokens::TOAST_TEXT_WARNING, &tokens::TOAST_BG_WARNING, 4.5);
    }

    #[test]
    fn primary_action_text_keeps_contrast_in_each_theme_and_interaction_state() {
        for id in [ThemeId::LightFlat, ThemeId::DarkFlat] {
            let theme = UiTheme::from_id(id);
            for background in [
                tokens::BUTTON_PRIMARY_BG,
                tokens::BUTTON_PRIMARY_BG_HOVER,
                tokens::BUTTON_PRIMARY_BG_PRESSED,
            ] {
                assert_theme_contrast_at_least(&theme, &tokens::BUTTON_PRIMARY_TEXT, &background, 4.5);
            }
        }
    }

    #[test]
    fn soft_overlay_shadow_tracks_theme_changes() {
        let mut app = App::new();
        app.insert_resource(UiTheme::from_id(ThemeId::LightFlat));
        app.add_plugins(ThemePlugin);
        let entity = app.world_mut().spawn(ThemeBoxShadow(Elevation::SoftOverlay)).id();
        app.update();
        assert_eq!(app.world().get::<BoxShadow>(entity).unwrap().0.len(), 2);
        app.insert_resource(UiTheme::from_id(ThemeId::DarkFlat));
        app.update();
        let shadow = &app.world().get::<BoxShadow>(entity).unwrap().0;
        assert_eq!(shadow.len(), 1);
        assert_eq!(shadow[0].color, Color::srgba_u8(0, 0, 0, 71));
    }

    #[test]
    fn theme_text_color_updates_svg_color_on_insert() {
        let mut app = App::new();
        app.insert_resource(UiTheme::from_id(ThemeId::LightFlat));
        app.add_plugins(ThemePlugin);

        let entity = app
            .world_mut()
            .spawn((
                UiSvg(Default::default()),
                Node::default(),
                ThemeTextColor(tokens::ACCENT),
            ))
            .id();

        app.update();

        let expected = UiTheme::from_id(ThemeId::LightFlat).color(&tokens::ACCENT);
        assert_eq!(
            app.world().entity(entity).get::<TextColor>().map(|c| c.0),
            Some(expected)
        );
        assert_eq!(
            app.world().entity(entity).get::<SvgColor>().map(|c| c.0),
            Some(expected)
        );
    }

    #[test]
    fn theme_text_color_updates_svg_color_when_theme_changes() {
        let mut app = App::new();
        app.insert_resource(UiTheme::from_id(ThemeId::LightFlat));
        app.add_plugins(ThemePlugin);

        let entity = app
            .world_mut()
            .spawn((
                UiSvg(Default::default()),
                Node::default(),
                ThemeTextColor(tokens::TEXT_SECONDARY),
            ))
            .id();

        app.update();

        app.insert_resource(UiTheme::from_id(ThemeId::DarkFlat));
        app.update();

        let expected = UiTheme::from_id(ThemeId::DarkFlat).color(&tokens::TEXT_SECONDARY);
        assert_eq!(
            app.world().entity(entity).get::<TextColor>().map(|c| c.0),
            Some(expected)
        );
        assert_eq!(
            app.world().entity(entity).get::<SvgColor>().map(|c| c.0),
            Some(expected)
        );
    }
}
