//! 鼠标光标自动设置系统。
//!
//! 根据鼠标悬停的实体自动切换光标形状。
//! 同时为常用交互组件（Button、MenuButton、MenuItem）自动添加 Pointer 光标。

use bevy::{
    app::{App, Plugin, PreUpdate},
    ecs::{
        component::Component,
        entity::Entity,
        hierarchy::ChildOf,
        lifecycle::Insert,
        query::{With, Without},
        reflect::ReflectComponent,
        resource::Resource,
        schedule::IntoScheduleConfigs,
        system::{Commands, Query, Res},
    },
    picking::{PickingSystems, hover::HoverMap, pointer::PointerId},
    prelude::On,
    reflect::{Reflect, std_traits::ReflectDefault},
    ui::InteractionDisabled,
    ui_widgets::{Button, MenuButton, MenuItem, MenuPopup, ModalDialogBarrier},
    window::{CursorIcon, SystemCursorIcon, Window},
};

use crate::{SwitchOutline, SwitchSlide};

/// 默认光标 Resource。
#[derive(Resource, Debug, Clone, Default, Reflect)]
#[reflect(Debug, Default)]
pub struct DefaultCursor(pub EntityCursor);

/// 实体级光标组件，指定鼠标悬停时的光标形状。
#[derive(Component, Debug, Clone, Reflect, PartialEq, Eq)]
#[reflect(Component, Debug, Default, PartialEq, Clone)]
pub enum EntityCursor {
    /// 系统光标
    System(SystemCursorIcon),
}

impl EntityCursor {
    /// 转为 CursorIcon。
    pub fn to_cursor_icon(&self) -> CursorIcon {
        match self {
            EntityCursor::System(icon) => CursorIcon::from(*icon),
        }
    }

    /// 比较是否与当前 CursorIcon 相同。
    pub fn eq_cursor_icon(&self, cursor_icon: &CursorIcon) -> bool {
        match (self, cursor_icon.as_system()) {
            (EntityCursor::System(system), Some(cursor)) => *system == *cursor,
            _ => false,
        }
    }
}

impl Default for EntityCursor {
    fn default() -> Self {
        EntityCursor::System(SystemCursorIcon::Default)
    }
}

/// 根据悬停实体自动更新窗口光标。
fn update_cursor(
    mut commands: Commands,
    hover_map: Option<Res<HoverMap>>,
    parent_query: Query<&ChildOf>,
    cursor_query: Query<&EntityCursor, Without<Window>>,
    disabled_buttons: Query<(), (With<Button>, With<InteractionDisabled>)>,
    q_windows: Query<(Entity, Option<&CursorIcon>), With<Window>>,
    r_default_cursor: Res<DefaultCursor>,
) {
    let disabled_cursor = EntityCursor::System(SystemCursorIcon::NotAllowed);
    let cursor_at = |entity| {
        if disabled_buttons.contains(entity) {
            Some(&disabled_cursor)
        } else {
            cursor_query.get(entity).ok()
        }
    };
    let cursor = hover_map
        .and_then(|hover_map| match hover_map.get(&PointerId::Mouse) {
            Some(hover_set) => hover_set.keys().find_map(|entity| {
                cursor_at(*entity).or_else(|| parent_query.iter_ancestors(*entity).find_map(cursor_at))
            }),
            None => None,
        })
        .unwrap_or(&r_default_cursor.0);

    for (window_ent, current_cursor) in q_windows.iter() {
        let needs_update = current_cursor.map(|c| !cursor.eq_cursor_icon(c)).unwrap_or(true);
        if needs_update {
            commands.entity(window_ent).insert(cursor.to_cursor_icon());
        }
    }
}

/// 光标管理插件。
///
/// 功能：
/// 1. 根据 `EntityCursor` 组件自动设置窗口光标
/// 2. 为 `Button`、`MenuButton`、`MenuItem` 组件自动添加 Pointer 光标
pub struct CursorPlugin;

impl Plugin for CursorPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<DefaultCursor>()
            // Overlay backgrounds should stop inheriting the opener's cursor.
            .register_required_components::<ModalDialogBarrier, EntityCursor>()
            .register_required_components::<MenuPopup, EntityCursor>()
            .add_systems(PreUpdate, update_cursor.in_set(PickingSystems::Last))
            .add_observer(auto_cursor_for_button)
            .add_observer(auto_cursor_for_menu_button)
            .add_observer(auto_cursor_for_menu_item)
            .add_observer(auto_cursor_for_switch)
            .add_observer(auto_cursor_for_switch_inner);
    }
}

// ─── 自动光标：为交互组件添加 Pointer 光标 ─────────────────────────────────

/// 当 `Button` 组件插入时, 如果实体没有 `EntityCursor`, 自动添加 Pointer 光标
fn auto_cursor_for_button(
    trigger: On<Insert<Button>>,
    mut commands: Commands,
    query: Query<Option<&EntityCursor>, With<Button>>,
) {
    let entity = trigger.entity;
    if let Ok(cursor) = query.get(entity) {
        if cursor.is_none() {
            commands
                .entity(entity)
                .insert(EntityCursor::System(SystemCursorIcon::Pointer));
        }
    }
}

/// 当 `MenuButton` 组件插入时, 如果实体没有 `EntityCursor`, 自动添加 Pointer 光标
fn auto_cursor_for_menu_button(
    trigger: On<Insert<MenuButton>>,
    mut commands: Commands,
    query: Query<Option<&EntityCursor>, With<MenuButton>>,
) {
    let entity = trigger.entity;
    if let Ok(cursor) = query.get(entity) {
        if cursor.is_none() {
            commands
                .entity(entity)
                .insert(EntityCursor::System(SystemCursorIcon::Pointer));
        }
    }
}

/// 当 `MenuItem` 组件插入时, 如果实体没有 `EntityCursor`, 自动添加 Pointer 光标
fn auto_cursor_for_menu_item(
    trigger: On<Insert<MenuItem>>,
    mut commands: Commands,
    query: Query<Option<&EntityCursor>, With<MenuItem>>,
) {
    let entity = trigger.entity;
    if let Ok(cursor) = query.get(entity) {
        if cursor.is_none() {
            commands
                .entity(entity)
                .insert(EntityCursor::System(SystemCursorIcon::Pointer));
        }
    }
}

fn auto_cursor_for_switch(
    trigger: On<Insert<SwitchOutline>>,
    mut commands: Commands,
    query: Query<Option<&EntityCursor>, With<SwitchOutline>>,
) {
    let entity = trigger.entity;
    if let Ok(cursor) = query.get(entity) {
        if cursor.is_none() {
            commands
                .entity(entity)
                .insert(EntityCursor::System(SystemCursorIcon::Pointer));
        }
    }
}

fn auto_cursor_for_switch_inner(
    trigger: On<Insert<SwitchSlide>>,
    mut commands: Commands,
    query: Query<Option<&EntityCursor>, With<SwitchSlide>>,
) {
    let entity = trigger.entity;
    if let Ok(cursor) = query.get(entity) {
        if cursor.is_none() {
            commands
                .entity(entity)
                .insert(EntityCursor::System(SystemCursorIcon::Pointer));
        }
    }
}

#[cfg(test)]
mod tests {
    use bevy::picking::backend::HitData;

    use super::*;

    #[test]
    fn hovered_button_switches_cursor_while_disabled() {
        let mut app = App::new();
        app.add_plugins(CursorPlugin);
        let world = app.world_mut();
        let window = world.spawn(Window::default()).id();
        let button = world.spawn(Button).id();
        let child = world.spawn(ChildOf(button)).id();
        let mut hover = HoverMap::default();
        hover
            .entry(PointerId::Mouse)
            .or_default()
            .insert(child, HitData::new(window, 0.0, None, None));
        world.insert_resource(hover);

        app.update();
        let current = |app: &App| {
            app.world()
                .get::<CursorIcon>(window)
                .and_then(CursorIcon::as_system)
                .copied()
        };
        assert_eq!(current(&app), Some(SystemCursorIcon::Pointer));

        app.world_mut().entity_mut(button).insert(InteractionDisabled);
        app.update();
        assert_eq!(current(&app), Some(SystemCursorIcon::NotAllowed));

        app.world_mut().entity_mut(button).remove::<InteractionDisabled>();
        app.update();
        assert_eq!(current(&app), Some(SystemCursorIcon::Pointer));
    }

    #[test]
    fn overlays_stop_inheriting_the_anchor_cursor() {
        let mut app = App::new();
        app.add_plugins(CursorPlugin);
        let world = app.world_mut();
        let window = world.spawn(Window::default()).id();
        let anchor = world.spawn(Button).id();
        let popover = world.spawn((ModalDialogBarrier, ChildOf(anchor))).id();
        let menu = world.spawn((MenuPopup::default(), ChildOf(anchor))).id();
        let item = world.spawn((MenuItem, ChildOf(menu))).id();
        let blank = world.spawn(ChildOf(popover)).id();

        for (hovered, expected) in [
            (blank, SystemCursorIcon::Default),
            (menu, SystemCursorIcon::Default),
            (item, SystemCursorIcon::Pointer),
            (anchor, SystemCursorIcon::Pointer),
        ] {
            let mut hover = HoverMap::default();
            hover
                .entry(PointerId::Mouse)
                .or_default()
                .insert(hovered, HitData::new(window, 0.0, None, None));
            app.world_mut().insert_resource(hover);
            app.update();
            assert_eq!(
                app.world().get::<CursorIcon>(window).and_then(CursorIcon::as_system),
                Some(&expected)
            );
        }
    }
}
