//! 主题系统
//!
//! 基于 bevy_feathers 的 ThemeToken 模式实现。
//! ThemeToken 是 SmolStr-based 设计令牌，通过 HashMap 查找颜色。
//! 组件使用 ThemeBackgroundColor / ThemeBorderColor / ThemeFontColor 声明式绑定令牌，
//! 系统自动将令牌解析为实际颜色并应用到实体。
//!
//! 容器用 [`ThemeFontColor`] 向后代传播文字色。叶子默认继承，
//! 指定 [`ThemeTextColor`] 时只覆盖自身。单色图标由 [`crate::icon::IconColorPlugin`]
//! 在主题和 CSS 更新之后统一读取最终的 [`TextColor`]。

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
    reflect::Reflect,
    text::TextColor,
    ui::{BackgroundColor, BorderColor, BoxShadow, ShadowStyle, Val},
};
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

/// 容器向子孙传播文字色，跳过自身。重新插入即可更新。
#[derive(Component, Clone, Debug, Reflect)]
#[require(PropagateOver::<TextColor>::default())]
#[component(immutable)]
#[reflect(Component, Clone)]
pub struct ThemeFontColor(pub ThemeToken);

/// 文字或图标独立着色，保持子孙原有的继承路径。
#[derive(Component, Clone, Debug, Reflect)]
#[require(TextColor, PropagateOver::<TextColor>::default())]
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
        bg.set_if_neq(BackgroundColor(theme.color(&theme_bg.0)));
    }
}

/// 当 ThemeBorderColor 被 insert 时，解析令牌并设置 BorderColor。
pub(crate) fn on_changed_border(
    trigger: On<Insert<ThemeBorderColor>>,
    mut q_theme_border: Query<(&mut BorderColor, &ThemeBorderColor)>,
    theme: Res<UiTheme>,
) {
    if let Ok((mut border, theme_border)) = q_theme_border.get_mut(trigger.entity) {
        border.set_if_neq(BorderColor::all(theme.color(&theme_border.0)));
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
        commands.entity(entity).insert_if_neq(Propagate(TextColor(color)));
    }
}

/// 当 ThemeTextColor 被 insert 时，直接设置 TextColor。
pub(crate) fn on_changed_text_color(
    trigger: On<Insert<ThemeTextColor>>,
    mut q: Query<(&mut TextColor, &ThemeTextColor)>,
    theme: Res<UiTheme>,
) {
    if let Ok((mut tc, theme_tc)) = q.get_mut(trigger.entity) {
        tc.set_if_neq(TextColor(theme.color(&theme_tc.0)));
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
        bg.set_if_neq(BackgroundColor(theme.color(token)));
    }
}

/// 当 ThemeBoxShadow 被 insert 时，解析层级生成 BoxShadow。
pub(crate) fn on_changed_box_shadow(
    trigger: On<Insert<ThemeBoxShadow>>,
    mut q: Query<(&mut BoxShadow, &ThemeBoxShadow)>,
    theme: Res<UiTheme>,
) {
    if let Ok((mut shadow, theme_shadow)) = q.get_mut(trigger.entity) {
        shadow.set_if_neq(theme_shadow.0.to_box_shadow(theme.color(&crate::tokens::SHADOW_COLOR)));
    }
}

/// 当 Hovered 状态变化且实体带有 ThemeHoverBackgroundColor 时，更新背景色。
pub(crate) fn hover_bg_system(
    mut q: Query<(&mut BackgroundColor, &ThemeHoverBackgroundColor, &Hovered), Changed<Hovered>>,
    theme: Res<UiTheme>,
) {
    for (mut bg, hover_bg, hovered) in q.iter_mut() {
        let token = if hovered.0 { &hover_bg.hover } else { &hover_bg.normal };
        bg.set_if_neq(BackgroundColor(theme.color(token)));
    }
}

/// 当 UiTheme 变化时，批量刷新所有 Theme* 组件。
pub(crate) fn update_theme(
    theme: Res<UiTheme>,
    mut q_bg: Query<(&mut BackgroundColor, &ThemeBackgroundColor)>,
    mut q_border: Query<(&mut BorderColor, &ThemeBorderColor)>,
    q_font: Query<(Entity, &ThemeFontColor)>,
    mut q_text_color: Query<(&mut TextColor, &ThemeTextColor)>,
    mut q_hover_bg: Query<(&mut BackgroundColor, &ThemeHoverBackgroundColor, &Hovered), Without<ThemeBackgroundColor>>,
    mut q_shadow: Query<(&mut BoxShadow, &ThemeBoxShadow)>,
    mut commands: Commands,
) {
    for (mut bg, theme_bg) in q_bg.iter_mut() {
        bg.set_if_neq(BackgroundColor(theme.color(&theme_bg.0)));
    }

    for (mut border, theme_border) in q_border.iter_mut() {
        border.set_if_neq(BorderColor::all(theme.color(&theme_border.0)));
    }

    for (entity, theme_font) in q_font.iter() {
        let color = theme.color(&theme_font.0);
        commands.entity(entity).insert_if_neq(Propagate(TextColor(color)));
    }

    for (mut tc, theme_tc) in &mut q_text_color {
        tc.set_if_neq(TextColor(theme.color(&theme_tc.0)));
    }

    for (mut bg, hover_bg, hovered) in q_hover_bg.iter_mut() {
        let token = if hovered.0 { &hover_bg.hover } else { &hover_bg.normal };
        bg.set_if_neq(BackgroundColor(theme.color(token)));
    }

    for (mut shadow, theme_shadow) in q_shadow.iter_mut() {
        shadow.set_if_neq(theme_shadow.0.to_box_shadow(theme.color(&crate::tokens::SHADOW_COLOR)));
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
        assert_theme_color(&dark, &tokens::ORDINARY_DANGER, Color::srgb_u8(0xff, 0xb0, 0xb3));
    }

    #[test]
    fn ordinary_theme_dark_colored_surface_text_tokens_stay_accessible() {
        let dark = UiTheme::from_id(ThemeId::DarkFlat);
        let shared_text_cases = [
            (&tokens::TEXT_PRIMARY, &tokens::BG_CARD),
            (&tokens::BADGE_TEXT_ON_COLOR, &tokens::BADGE_BG_PRIMARY),
            (&tokens::BADGE_TEXT_ON_COLOR, &tokens::BADGE_BG_INFO),
            (&tokens::BADGE_TEXT_ON_COLOR, &tokens::BADGE_BG_SUCCESS),
            (&tokens::BADGE_TEXT_ON_COLOR, &tokens::BADGE_BG_DANGER),
        ];

        for (text_token, background_token) in shared_text_cases {
            assert_theme_contrast_at_least(&dark, text_token, background_token, 4.5);
        }

        assert_theme_contrast_at_least(&dark, &tokens::BADGE_TEXT_WARNING, &tokens::BADGE_BG_WARNING, 4.5);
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
    fn checkbox_mark_is_legible_in_the_frame_the_page_selects_it() {
        let mut app = App::new();
        app.insert_resource(UiTheme::from_id(ThemeId::DarkFlat))
            .add_plugins((ThemePlugin, crate::CheckboxPlugin));
        let control = app
            .world_mut()
            .spawn(crate::checkbox((), Spawn(Text::new("Exact"))))
            .id();
        app.add_systems(Update, move |world: &mut World| {
            crate::design_system::set_checked(world, control, true)
        });
        let frame = app.world().get::<Children>(control).unwrap()[0];
        let mark = app.world().get::<Children>(frame).unwrap()[0];

        for id in [ThemeId::DarkFlat, ThemeId::LightFlat] {
            app.insert_resource(UiTheme::from_id(id));
            app.update();
            let world = app.world();
            let fill = world.get::<BackgroundColor>(frame).unwrap().0;
            let ink = world.get::<BorderColor>(mark).unwrap().bottom;
            assert_eq!(world.get::<Visibility>(mark), Some(&Visibility::Inherited));
            assert_eq!(fill, world.resource::<UiTheme>().color(&tokens::ACCENT));
            assert!(contrast_ratio(ink, fill) >= 4.5);
        }
    }

    #[test]
    fn icon_tint_follows_the_final_text_color_and_keeps_original_artwork() {
        use crate::icon::{IconColorPlugin, PreserveIconColors};
        use bevy_resvg::prelude::{SvgColor, UiSvg};

        let mut app = App::new();
        app.insert_resource(UiTheme::from_id(ThemeId::LightFlat))
            .add_plugins((ThemePlugin, IconColorPlugin));
        let icon = || (UiSvg::default(), ThemeTextColor(tokens::TEXT_SECONDARY));
        let tinted = app.world_mut().spawn(icon()).id();
        let original = app.world_mut().spawn((icon(), PreserveIconColors)).id();
        let unchanged = app.world().get::<SvgColor>(original).unwrap().0;
        for id in [ThemeId::LightFlat, ThemeId::DarkFlat] {
            let theme = UiTheme::from_id(id);
            let expected = theme.color(&tokens::TEXT_SECONDARY);
            app.insert_resource(theme);
            app.update();
            assert_eq!(app.world().get::<TextColor>(tinted).unwrap().0, expected);
            assert_eq!(app.world().get::<SvgColor>(tinted).unwrap().0, expected);
            assert_eq!(app.world().get::<SvgColor>(original).unwrap().0, unchanged);
        }
    }
}
