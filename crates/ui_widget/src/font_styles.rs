//! 可继承字体样式系统。
//!
//! InheritableFont 组件通过 Propagate 向下传播 TextFont 给子文本实体。

use bevy::{
    app::{Propagate, PropagateOver},
    asset::{AssetServer, Handle},
    ecs::{
        component::Component,
        lifecycle::Insert,
        observer::On,
        reflect::ReflectComponent,
        system::{Commands, Query, Res},
    },
    reflect::{Reflect, prelude::ReflectDefault},
    text::{Font, FontSize, FontSource, FontWeight, TextFont},
};
use smol_str::SmolStr;

use crate::theme::ThemedText;

/// UI 语义字体源。
///
/// 默认值使用 Bevy 默认 `Font` handle。
#[derive(Clone, Debug, Default, Reflect, PartialEq)]
#[reflect(Default)]
pub enum UiFontSource {
    /// 默认 UI 字体，映射为默认 `Font` handle。
    #[default]
    DefaultUi,
    /// 系统 UI 字体。
    SystemUi,
    /// UI 无衬线字体。
    UiSansSerif,
    /// 通用无衬线字体。
    SansSerif,
    /// 显式字体族名。
    Family(SmolStr),
    /// 显式字体资源 handle。
    Handle(Handle<Font>),
    /// 显式字体资源路径。
    Path(String),
}

impl UiFontSource {
    /// 从路径创建显式字体源。
    pub fn from_path(path: &str) -> Self {
        Self::Path(path.to_string())
    }

    /// 从字体 handle 创建显式字体源。
    pub fn from_handle(handle: Handle<Font>) -> Self {
        Self::Handle(handle)
    }

    /// 从字体族名创建显式字体源。
    pub fn from_family(family: impl Into<SmolStr>) -> Self {
        Self::Family(family.into())
    }

    fn to_font_source(&self, assets: &AssetServer, wake: Option<&crate::UiWake>) -> FontSource {
        match self {
            Self::DefaultUi => FontSource::Handle(Handle::<Font>::default()),
            Self::SystemUi => FontSource::system_ui(),
            Self::UiSansSerif => FontSource::ui_sans_serif(),
            Self::SansSerif => FontSource::sans_serif(),
            Self::Family(family) => FontSource::Family(family.clone()),
            Self::Handle(handle) => FontSource::Handle(handle.clone()),
            Self::Path(path) => {
                let mut builder = assets.load_builder();
                if assets.get_handle::<Font>(path.clone()).is_none()
                    && let Some(wake) = wake
                {
                    builder = builder.with_guard(wake.guard());
                }
                FontSource::Handle(builder.load::<Font>(path.clone()))
            }
        }
    }
}

impl From<Handle<Font>> for UiFontSource {
    fn from(handle: Handle<Font>) -> Self {
        Self::from_handle(handle)
    }
}

impl From<&str> for UiFontSource {
    fn from(path: &str) -> Self {
        Self::from_path(path)
    }
}

impl From<String> for UiFontSource {
    fn from(path: String) -> Self {
        Self::Path(path)
    }
}

/// 构造普通 UI 文本字体，默认使用默认 `Font` handle。
pub fn ui_text_font(font_size: impl Into<FontSize>) -> TextFont {
    TextFont {
        font: FontSource::Handle(Handle::<Font>::default()),
        font_size: font_size.into(),
        ..Default::default()
    }
}

/// 可继承字体组件。
///
/// 插入到实体后，会加载指定字体并通过 Propagate 向下传播给带 ThemedText 标记的子文本实体。
#[derive(Component, Default, Clone, Debug, Reflect)]
#[reflect(Component, Default)]
#[require(ThemedText, PropagateOver::<TextFont>::default())]
pub struct InheritableFont {
    /// 字体源。
    pub font: UiFontSource,
    /// 字号
    pub font_size: FontSize,
    /// 字重，默认正常；通用按钮使用 medium。
    pub weight: FontWeight,
}

impl InheritableFont {
    /// 从任意 UI 字体源创建。
    pub fn from_source(font: UiFontSource, size: f32) -> Self {
        Self {
            font,
            font_size: FontSize::Px(size),
            weight: FontWeight::NORMAL,
        }
    }

    /// 使用默认 UI 字体和指定字号创建。
    pub fn with_size(font_size: FontSize) -> Self {
        Self {
            font: UiFontSource::DefaultUi,
            font_size,
            weight: FontWeight::NORMAL,
        }
    }

    /// 为继承文本指定字重。
    pub fn with_weight(mut self, weight: FontWeight) -> Self {
        self.weight = weight;
        self
    }

    /// 使用默认 UI 字体创建。
    pub fn new(size: f32) -> Self {
        Self::with_size(FontSize::Px(size))
    }

    /// 从路径创建。
    pub fn from_path(path: &str, size: f32) -> Self {
        Self::from_source(UiFontSource::from_path(path), size)
    }

    /// 从字体 handle 创建。
    pub fn from_handle(handle: Handle<Font>, size: f32) -> Self {
        Self::from_source(UiFontSource::from_handle(handle), size)
    }

    /// 从字体族名创建。
    pub fn from_family(family: impl Into<SmolStr>, size: f32) -> Self {
        Self::from_source(UiFontSource::from_family(family), size)
    }
}

/// Observer: InheritableFont 变化时，加载字体并向下传播 TextFont。
pub(crate) fn on_changed_font(
    insert: On<Insert<InheritableFont>>,
    font_style: Query<&InheritableFont>,
    assets: Res<AssetServer>,
    wake: Option<Res<crate::UiWake>>,
    mut commands: Commands,
) {
    if let Ok(style) = font_style.get(insert.entity) {
        commands.entity(insert.entity).insert(Propagate(TextFont {
            font: style.font.to_font_source(&assets, wake.as_deref()),
            font_size: style.font_size,
            weight: style.weight,
            ..Default::default()
        }));
    }
}
