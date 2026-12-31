//! 鼠标光标自动设置系统。
//!
//! 根据鼠标悬停的实体自动切换光标形状。
//! 原生交互控件声明默认光标，显式指定的光标优先。

use bevy::{
    app::{App, Plugin, PreUpdate},
    ecs::{
        component::Component,
        entity::Entity,
        hierarchy::ChildOf,
        query::{Has, With, Without},
        reflect::ReflectComponent,
        resource::Resource,
        schedule::IntoScheduleConfigs,
        system::{Commands, Query, Res},
    },
    picking::{PickingSystems, hover::HoverMap, pointer::PointerId},
    reflect::{Reflect, std_traits::ReflectDefault},
    ui::InteractionDisabled,
    ui_widgets::{
        Button, Checkbox, ListItem, MenuButton, MenuItem, MenuPopup, ModalDialogBarrier, RadioButton, Slider, Tab,
    },
    window::{CursorIcon, SystemCursorIcon, Window},
};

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
    cursor_query: Query<(&EntityCursor, Has<InteractionDisabled>), Without<Window>>,
    q_windows: Query<(Entity, Option<&CursorIcon>), With<Window>>,
    r_default_cursor: Res<DefaultCursor>,
) {
    let disabled_cursor = EntityCursor::System(SystemCursorIcon::NotAllowed);
    let cursor_at = |entity| {
        let (cursor, disabled) = cursor_query.get(entity).ok()?;
        Some(if disabled { &disabled_cursor } else { cursor })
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
pub struct CursorPlugin;

impl Plugin for CursorPlugin {
    fn build(&self, app: &mut App) {
        let pointer = || EntityCursor::System(SystemCursorIcon::Pointer);
        app.init_resource::<DefaultCursor>()
            .register_required_components_with::<Button, EntityCursor>(pointer)
            .register_required_components_with::<MenuButton, EntityCursor>(pointer)
            .register_required_components_with::<MenuItem, EntityCursor>(pointer)
            .register_required_components_with::<Checkbox, EntityCursor>(pointer)
            .register_required_components_with::<RadioButton, EntityCursor>(pointer)
            .register_required_components_with::<Tab, EntityCursor>(pointer)
            .register_required_components_with::<ListItem, EntityCursor>(pointer)
            .register_required_components_with::<Slider, EntityCursor>(pointer)
            // Overlay backgrounds should stop inheriting the opener's cursor.
            .register_required_components::<ModalDialogBarrier, EntityCursor>()
            .register_required_components::<MenuPopup, EntityCursor>()
            .add_systems(PreUpdate, update_cursor.in_set(PickingSystems::Last));
    }
}

#[cfg(test)]
mod tests {
    use bevy::picking::backend::HitData;

    use super::*;

    #[test]
    fn hovered_controls_follow_disabled_state_without_mouse_movement() {
        let mut app = App::new();
        app.add_plugins(CursorPlugin);
        let world = app.world_mut();
        let window = world.spawn(Window::default()).id();
        let button = world.spawn(Button).id();
        let toggle = world
            .spawn(crate::design_system::switch_control("Receive".into(), ()))
            .id();

        for control in [button, toggle] {
            let child = app.world_mut().spawn(ChildOf(control)).id();
            let mut hover = HoverMap::default();
            hover
                .entry(PointerId::Mouse)
                .or_default()
                .insert(child, HitData::new(window, 0.0, None, None));
            app.world_mut().insert_resource(hover);
            for disabled in [false, true, false] {
                if disabled {
                    app.world_mut().entity_mut(control).insert(InteractionDisabled);
                } else {
                    app.world_mut().entity_mut(control).remove::<InteractionDisabled>();
                }
                app.update();
                let expected = if disabled {
                    SystemCursorIcon::NotAllowed
                } else {
                    SystemCursorIcon::Pointer
                };
                assert_eq!(
                    app.world().get::<CursorIcon>(window).and_then(CursorIcon::as_system),
                    Some(&expected)
                );
            }
        }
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
