//! 共享功能 Handler 方法
//!
//! - `trust` — 权限检查、信任级别管理、昵称管理
//! - `browse` — 远程浏览、共享开关、设置、封面获取、订阅通知
//! - `clone_favorite` — 克隆、收藏、取消收藏、Music 去重
//! - `pairing` — PIN 绑定配对流程

#[cfg(not(feature = "local-preview"))]
mod browse;
mod clone_favorite;
#[cfg(not(feature = "local-preview"))]
mod pairing;
pub(crate) mod remote_library_read;
#[cfg(not(feature = "local-preview"))]
mod trust;

pub(crate) use lianyin_share::structs::identity::peer_display_name;
