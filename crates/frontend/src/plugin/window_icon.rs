//! 窗口图标插件 — 通过 winit 底层 API 设置主窗口图标。
//!
//! 参考 Bevy PR [#21259](https://github.com/bevyengine/bevy/pull/21259)
//! 的 `WindowIcon` 组件架构，适配 Bevy 0.18 无内置窗口图标支持的现状。
//!
//! 图标由 `bun run ly icons` 预渲染为 64×64 直通 Alpha RGBA，编译期嵌入二进制。
//! 插件仅在桌面端（非 Android）编译启用。
//!
//! ## 架构
//!
//! - 通过 `NonSendMarker` 参数将系统固定到主线程（与 `changed_windows` 相同机制）
//! - 直接查询 ECS 中的 `Window` 实体
//! - 通过 `WINIT_WINDOWS` 线程局部获取底层 winit 窗口
//! - 调用 `winit::Window::set_window_icon()` 设置图标
//! - 使用 `WindowIconSet` 资源标记完成状态

use bevy::ecs::system::NonSendMarker;
use bevy::prelude::*;
use tracing::{debug, error};

/// 窗口图标插件（仅桌面端）。
pub struct WindowIconPlugin;

impl Plugin for WindowIconPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(Update, setup_window_icon);
    }
}

/// 标记窗口图标已设置完成。
#[derive(Resource)]
struct WindowIconSet;

/// 等待 `Window` 实体就绪后设置窗口图标。
///
/// `_marker: NonSendMarker` 将系统固定到主线程（与 `bevy_winit::changed_windows` 相同机制），
/// 保证能访问到 winit event loop 所在线程的 `WINIT_WINDOWS` 线程局部。
fn setup_window_icon(
    _marker: NonSendMarker,
    window_query: Query<Entity, With<Window>>,
    mut frame_count: Local<u32>,
    mut commands: Commands,
    window_icon_set: Option<Res<WindowIconSet>>,
) {
    if window_icon_set.is_some() {
        return;
    }

    *frame_count += 1;

    const ICON_RGBA: &[u8] = include_bytes!("../../embedded-assets/icons/window-icon-64.rgba");
    const ICON_SIZE: u32 = 64;

    let Some(window_entity) = window_query.iter().next() else {
        if *frame_count > 10 && *frame_count % 60 == 0 {
            debug!(frame = *frame_count, "WindowIcon: waiting for Window entity");
        }
        return;
    };

    debug!(
        entity = ?window_entity,
        frame = *frame_count,
        "WindowIcon: found Window entity, setting icon ({}×{})",
        ICON_SIZE, ICON_SIZE
    );

    let icon = match winit::window::Icon::from_rgba(ICON_RGBA.to_vec(), ICON_SIZE, ICON_SIZE) {
        Ok(icon) => icon,
        Err(e) => {
            error!(error = %e, "WindowIcon: failed to create winit::Icon");
            commands.insert_resource(WindowIconSet);
            return;
        }
    };

    let set = bevy_winit::WINIT_WINDOWS.with_borrow(|ww| {
        debug!(
            winit_window_count = ww.windows.len(),
            entity_map_count = ww.entity_to_winit.len(),
            "WindowIcon: WINIT_WINDOWS state"
        );
        ww.get_window(window_entity).is_some_and(|w| {
            w.set_window_icon(Some(icon));
            true
        })
    });

    if set {
        debug!("WindowIcon: icon set successfully via winit");
    } else {
        error!(entity = ?window_entity, "WindowIcon: winit window not found in WINIT_WINDOWS");
    }

    commands.insert_resource(WindowIconSet);
}
