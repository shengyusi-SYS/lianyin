//! 资源引用工具：可通过 Handle 或路径指定资源。

use bevy::asset::{Asset, Handle};
use bevy::reflect::Reflect;

/// 通过 Handle 或路径引用资源。
#[derive(Clone, Debug, Reflect)]
pub enum HandleOrPath<T: Asset> {
    /// 通过 Handle 引用
    Handle(Handle<T>),
    /// 通过路径引用
    Path(String),
}

impl<T: Asset> Default for HandleOrPath<T> {
    fn default() -> Self {
        Self::Handle(Handle::default())
    }
}

impl<T: Asset> PartialEq for HandleOrPath<T> {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (HandleOrPath::Handle(h1), HandleOrPath::Handle(h2)) => h1 == h2,
            (HandleOrPath::Path(p1), HandleOrPath::Path(p2)) => p1 == p2,
            _ => false,
        }
    }
}

impl<T: Asset> From<Handle<T>> for HandleOrPath<T> {
    fn from(h: Handle<T>) -> Self {
        HandleOrPath::Handle(h)
    }
}

impl<T: Asset> From<&str> for HandleOrPath<T> {
    fn from(p: &str) -> Self {
        HandleOrPath::Path(p.to_string())
    }
}

impl<T: Asset> From<String> for HandleOrPath<T> {
    fn from(p: String) -> Self {
        HandleOrPath::Path(p)
    }
}
