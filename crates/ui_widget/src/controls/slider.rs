//! 滑块控件
//!
//! 基于 bevy_ui_widgets::Slider 的主题化包装。
//! 包含细轨道和滑块指示器，通过 ThemeToken 驱动颜色。
//!
//! # 变体
//!
//! - [`SliderVariant::Standard`]：thumb 始终可见并带阴影（适用于音量等独立控件）
//! - [`SliderVariant::Progress`]：thumb 默认隐藏、hover 时显示并带阴影（适用于播放进度）
//!
//! # 使用
//!
//! ```rust,ignore
//! commands.spawn((
//!     slider(
//!         SliderProps { value: 0.5, max: 1.0, ..default() },
//!         Node { width: percent(100), ..default() },
//!     ),
//!     On::<ValueChange<f32>>::run(|ev: Res<ListenerInput<ValueChange<f32>>>| {
//!         info!("value = {}", ev.value);
//!     }),
//! ));
//! ```
//!
//! # 组件
//!
//! - [`SliderVariant`] — 标准 / 进度条风格
//! - [`SliderProps`] — 构建参数（value、min、max、variant、height）
//! - [`slider()`] — 构建函数，返回 `impl Bundle`
//!
//! # 事件
//!
//! * `bevy::ui_widgets::ValueChange<f32>` — 值变化时触发

use bevy::{
    app::{Plugin, PostUpdate, PreUpdate},
    color::Color,
    ecs::{
        bundle::Bundle,
        change_detection::{DetectChanges, Ref},
        children,
        component::Component,
        entity::Entity,
        hierarchy::Children,
        lifecycle::RemovedComponents,
        name::Name,
        query::{Added, Changed, Has, Or, Spawned, With, Without},
        reflect::ReflectComponent,
        schedule::IntoScheduleConfigs,
        system::{Commands, Query},
    },
    input_focus::tab_navigation::TabIndex,
    picking::{Pickable, PickingSystems, hover::Hovered},
    reflect::{Reflect, prelude::ReflectDefault},
    ui::{
        AlignItems, BorderRadius, BoxShadow, ComputedNode, InteractionDisabled, JustifyContent, LayoutConfig, Node,
        PositionType, UiRect, UiSystems, Val,
    },
    ui_widgets::{
        Slider, SliderDragState, SliderPrecision, SliderRange, SliderThumb as NativeThumb, SliderValue, TrackClick,
        ValueChange,
    },
    window::SystemCursorIcon,
};

use super::scroll::ScrollGestureCapture;
pub use super::slider_input::{SliderInteractionEnd, cancel_slider_interaction};
use crate::{constants::size, cursor::EntityCursor, theme::ThemeBackgroundColor, tokens};

/// 滑块变体。
#[derive(Component, Default, Clone, Reflect, Debug, PartialEq, Eq)]
#[reflect(Component, Clone, Default)]
pub enum SliderVariant {
    /// 标准滑块：thumb 始终可见并带阴影（音量控制等）
    #[default]
    Standard,
    /// 进度条风格：thumb 默认隐藏，hover 时显示并带阴影（播放进度等）
    Progress,
}

/// 滑块构建参数。
/// 局部配色可在 `slider` 的 overrides 传入 `tokens::ControlPalette::Zone`。
pub struct SliderProps {
    /// 当前值
    pub value: f32,
    /// 最小值
    pub min: f32,
    /// 最大值
    pub max: f32,
    /// 滑块变体
    pub variant: SliderVariant,
    /// 自定义高度（点击命中区域高度，默认 ROW_HEIGHT = 32px）
    pub height: Option<Val>,
}

impl Default for SliderProps {
    fn default() -> Self {
        Self {
            value: 0.0,
            min: 0.0,
            max: 1.0,
            variant: SliderVariant::Standard,
            height: None,
        }
    }
}

/// 内部标记组件。
#[derive(Component, Default, Clone, Reflect)]
#[reflect(Component, Clone, Default)]
#[require(SliderPresentation)]
struct SliderStyle;

/// Shared slider scope. Native input and geometry are identical regardless of
/// which presentation builds the track and thumb.
#[derive(Component, Default)]
#[require(Slider, super::slider_input::PointerInteraction, ScrollGestureCapture)]
pub(crate) struct SliderPresentation;

#[derive(Component, Default, Clone)]
pub struct SliderFill;

/// Snap continuously driven slider geometry to physical pixels. Native input
/// and accessibility continue to use the exact value.
#[derive(Component)]
pub struct SliderPixelSnap;

#[derive(Component)]
struct SliderTrack;

/// 滑块指示器标记。
#[derive(Component, Default, Clone, Reflect)]
#[reflect(Component, Clone, Default)]
struct SliderThumb;

// ─── 辅助函数 ────────────────────────────────────────────────

/// Thumb 悬停时的阴影效果。
fn thumb_shadow() -> BoxShadow {
    BoxShadow::new(
        Color::srgba_u8(0, 0, 0, 38),
        Val::Px(0.0),
        Val::Px(2.0),
        Val::Px(0.0),
        Val::Px(6.0),
    )
}

/// 无阴影。
fn thumb_shadow_none() -> BoxShadow {
    BoxShadow(vec![])
}

/// 根据状态和变体计算 thumb 的颜色和阴影。
fn thumb_style(disabled: bool, hovered: bool, variant: &SliderVariant) -> (crate::theme::ThemeToken, BoxShadow) {
    if disabled {
        return (tokens::BG_TRANSPARENT, thumb_shadow_none());
    }

    match variant {
        SliderVariant::Standard => {
            // 始终可见，hover 时高亮
            let token = if hovered {
                tokens::SLIDER_THUMB_HOVER
            } else {
                tokens::SLIDER_THUMB
            };
            (token, thumb_shadow())
        }
        SliderVariant::Progress => {
            // 默认隐藏，hover 时显示并带阴影
            if hovered {
                (tokens::SLIDER_THUMB_HOVER, thumb_shadow())
            } else {
                (tokens::BG_TRANSPARENT, thumb_shadow_none())
            }
        }
    }
}

// ─── Bundle 构建函数 ───────────────────────────────────────────

// Only the outer ends are rounded; adjacent segments never overlap.
fn segment_radius(left: bool, right: bool) -> BorderRadius {
    let left = Val::Px(if left { 2.0 } else { 0.0 });
    let right = Val::Px(if right { 2.0 } else { 0.0 });
    BorderRadius {
        top_left: (left).into(),
        bottom_left: (left).into(),
        top_right: (right).into(),
        bottom_right: (right).into(),
    }
}

/// 轨道背景 Bundle
///
/// 居中定位，高度 4px，圆角 2px，点击穿透到父级。
fn slider_track_bundle(pct: f32) -> impl Bundle {
    (
        Node {
            position_type: PositionType::Absolute,
            left: Val::Percent(pct),
            width: Val::Percent(100.0 - pct),
            height: Val::Px(4.0),
            top: Val::Percent(50.0),
            margin: UiRect::top(Val::Px(-2.0)),
            border_radius: segment_radius(pct == 0.0, true),
            ..Default::default()
        },
        SliderTrack,
        ThemeBackgroundColor(tokens::SLIDER_TRACK),
        Pickable::IGNORE,
    )
}

/// 轨道填充 Bundle
///
/// 居中定位，宽度按百分比填充，点击穿透到父级。
fn slider_fill_bundle(pct: f32) -> impl Bundle {
    (
        Node {
            position_type: PositionType::Absolute,
            left: Val::Px(0.0),
            width: Val::Percent(pct),
            height: Val::Px(4.0),
            top: Val::Percent(50.0),
            margin: UiRect::top(Val::Px(-2.0)),
            border_radius: segment_radius(true, pct == 100.0),
            ..Default::default()
        },
        SliderFill,
        ThemeBackgroundColor(tokens::SLIDER_FILL),
        Pickable::IGNORE,
    )
}

/// 滑块指示器 Bundle
///
/// 圆形 12px×12px，居中定位，根据变体决定初始显示状态。
fn slider_thumb_bundle(pct: f32, thumb_token: crate::theme::ThemeToken, shadow: BoxShadow) -> impl Bundle {
    (
        Node {
            position_type: PositionType::Absolute,
            left: Val::Percent(pct),
            top: Val::Percent(50.0),
            margin: UiRect {
                left: Val::Px(-6.0),
                top: Val::Px(-6.0),
                ..Default::default()
            },
            width: Val::Px(12.0),
            height: Val::Px(12.0),
            border_radius: BorderRadius::all(Val::Px(6.0)),
            ..Default::default()
        },
        SliderThumb,
        ThemeBackgroundColor(thumb_token),
        shadow,
    )
}

// ─── 公开 API ────────────────────────────────────────────────

/// 创建滑块。
///
/// # 结构层级
/// ```text
/// Slider             ← 点击命中区域，高度可配
///   ├─ Track         ← 轨道背景（4px 灰色圆角条）
///   ├─ Fill          ← 填充进度（宽度按百分比）
///   └─ Thumb         ← 滑块指示器（12px 圆形）
/// ```
///
/// # 事件
/// * `bevy::ui_widgets::ValueChange<f32>` — 值变化时触发
/// * 可通过 `InteractionDisabled` 禁用
pub fn slider<B: Bundle>(props: SliderProps, overrides: B) -> impl Bundle {
    let range = SliderRange::new(props.min, props.max);
    let pct = fraction(props.value, &range) * 100.0;

    let is_progress = props.variant == SliderVariant::Progress;
    // Progress 变体初始 thumb 透明；Standard 变体始终可见
    let initial_thumb_token = if is_progress {
        tokens::BG_TRANSPARENT
    } else {
        tokens::SLIDER_THUMB
    };
    let initial_shadow = if is_progress {
        thumb_shadow_none()
    } else {
        thumb_shadow()
    };

    (
        Node {
            height: props.height.unwrap_or(size::ROW_HEIGHT),
            justify_content: JustifyContent::Center,
            align_items: AlignItems::Center,
            flex_grow: 1.0,
            ..Default::default()
        },
        slider_root(props.value, range, TrackClick::Drag),
        Name::new("Slider"),
        SliderStyle,
        props.variant,
        SliderPrecision(0),
        EntityCursor::System(SystemCursorIcon::Pointer),
        overrides,
        // 用 children! 声明式组合 3 个静态子节点
        children![
            slider_track_bundle(pct),
            slider_fill_bundle(pct),
            slider_thumb_bundle(pct, initial_thumb_token, initial_shadow),
        ],
    )
}

pub(crate) fn slider_root(
    value: f32,
    range: SliderRange,
    track_click: TrackClick,
) -> (Slider, SliderValue, SliderRange, LayoutConfig, TabIndex, Hovered) {
    (
        Slider {
            track_click,
            ..Default::default()
        },
        SliderValue(value),
        range,
        // Keep fractional thumb sizes stable while the position changes.
        LayoutConfig { use_rounding: false },
        TabIndex(0),
        Hovered::default(),
    )
}

// ─── 样式更新系统 ────────────────────────────────────────────

/// 系统：初始化和状态变化时更新滑块颜色。
fn update_slider_styles(
    q_sliders: Query<
        (Entity, Has<InteractionDisabled>, &Hovered, &SliderVariant),
        (
            With<SliderStyle>,
            Or<(
                Spawned,
                Added<InteractionDisabled>,
                Changed<Hovered>,
                Changed<tokens::ControlPalette>,
            )>,
        ),
    >,
    q_children: Query<&Children>,
    q_fill: Query<&ThemeBackgroundColor, With<SliderFill>>,
    q_thumb: Query<&ThemeBackgroundColor, (With<SliderThumb>, Without<SliderFill>)>,
    q_palettes: Query<&tokens::ControlPalette>,
    q_track: Query<&ThemeBackgroundColor, With<SliderTrack>>,
    mut commands: Commands,
) {
    for (ent, disabled, hovered, variant) in q_sliders.iter() {
        let palette = q_palettes.get(ent).copied().unwrap_or_default();
        let cursor = match disabled {
            true => SystemCursorIcon::NotAllowed,
            false => SystemCursorIcon::Pointer,
        };
        commands.entity(ent).insert(EntityCursor::System(cursor));

        let fill_token = match disabled {
            true => tokens::SLIDER_FILL_DISABLED,
            false => tokens::SLIDER_FILL,
        };

        let fill_token = palette.map(fill_token);
        let (new_thumb_token, new_thumb_shadow) = thumb_style(disabled, hovered.0, variant);

        let new_thumb_token = palette.map(new_thumb_token);
        q_children.iter_descendants(ent).for_each(|child| {
            if q_palettes.contains(ent)
                && let Ok(bg) = q_track.get(child)
            {
                let track_token = palette.map(tokens::SLIDER_TRACK);
                if bg.0 != track_token {
                    commands.entity(child).insert(ThemeBackgroundColor(track_token));
                }
            }
            if let Ok(bg) = q_fill.get(child) {
                if bg.0 != fill_token {
                    commands.entity(child).insert(ThemeBackgroundColor(fill_token.clone()));
                }
            }
            if let Ok(bg) = q_thumb.get(child) {
                if bg.0 != new_thumb_token {
                    commands
                        .entity(child)
                        .insert(ThemeBackgroundColor(new_thumb_token.clone()));
                }
                commands.entity(child).insert(new_thumb_shadow.clone());
            }
        });
    }
}

fn update_slider_styles_remove(
    q_sliders: Query<(Entity, &Hovered, &SliderVariant)>,
    mut removed: RemovedComponents<InteractionDisabled>,
    q_children: Query<&Children>,
    q_fill: Query<&ThemeBackgroundColor, With<SliderFill>>,
    q_thumb: Query<&ThemeBackgroundColor, (With<SliderThumb>, Without<SliderFill>)>,
    q_palettes: Query<&tokens::ControlPalette>,
    q_track: Query<&ThemeBackgroundColor, With<SliderTrack>>,
    mut commands: Commands,
) {
    removed.read().for_each(|ent| {
        if let Ok((e, hovered, variant)) = q_sliders.get(ent) {
            let palette = q_palettes.get(e).copied().unwrap_or_default();
            let fill_token = palette.map(tokens::SLIDER_FILL);
            commands
                .entity(e)
                .insert(EntityCursor::System(SystemCursorIcon::Pointer));

            let (new_thumb_token, new_thumb_shadow) = thumb_style(false, hovered.0, variant);

            let new_thumb_token = palette.map(new_thumb_token);
            q_children.iter_descendants(e).for_each(|child| {
                if q_palettes.contains(e)
                    && let Ok(bg) = q_track.get(child)
                {
                    let track_token = palette.map(tokens::SLIDER_TRACK);
                    if bg.0 != track_token {
                        commands.entity(child).insert(ThemeBackgroundColor(track_token));
                    }
                }
                if let Ok(bg) = q_fill.get(child) {
                    if bg.0 != fill_token {
                        commands.entity(child).insert(ThemeBackgroundColor(fill_token.clone()));
                    }
                }
                if let Ok(bg) = q_thumb.get(child) {
                    if bg.0 != new_thumb_token {
                        commands
                            .entity(child)
                            .insert(ThemeBackgroundColor(new_thumb_token.clone()));
                    }
                    commands.entity(child).insert(new_thumb_shadow.clone());
                }
            });
        }
    });
}

fn fraction(value: f32, range: &SliderRange) -> f32 {
    if range.span() > 0.0 {
        range.thumb_position(value).clamp(0.0, 1.0)
    } else {
        0.0
    }
}

fn update_position(
    mut node: bevy::prelude::Mut<Node>,
    position: Option<Val>,
    width: Option<Val>,
    radius: Option<BorderRadius>,
) {
    if let Some(left) = position
        && node.left != left
    {
        node.left = left;
    }
    if let Some(width) = width
        && node.width != width
    {
        node.width = width;
    }
    if let Some(radius) = radius
        && node.border_radius != radius
    {
        node.border_radius = radius;
    }
}

/// Project the same range fraction into the track and thumb. The split track
/// keeps its outside caps and the inset native thumb matches Bevy's hit math.
fn update_slider_pos(
    sliders: Query<
        (
            Entity,
            Ref<SliderValue>,
            Ref<SliderRange>,
            Option<&ComputedNode>,
            Has<SliderStyle>,
            Has<SliderPixelSnap>,
            Option<&SliderDragState>,
        ),
        With<SliderPresentation>,
    >,
    children: Query<&Children>,
    mut parts: Query<
        (
            &mut Node,
            Has<SliderTrack>,
            Has<SliderFill>,
            Has<SliderThumb>,
            Option<&ComputedNode>,
        ),
        Or<(
            With<SliderTrack>,
            With<SliderFill>,
            With<SliderThumb>,
            With<NativeThumb>,
        )>,
    >,
) {
    for (root, value, range, bounds, split, snap, drag) in &sliders {
        if split && !value.is_changed() && !range.is_changed() {
            continue;
        }
        let fraction = fraction(value.0, &range);
        let visual_fraction = if snap
            && !drag.is_some_and(|drag| drag.dragging)
            && let Some(width) = bounds.map(|node| node.size().x).filter(|width| *width > 0.0)
        {
            (fraction * width).round() / width
        } else {
            fraction
        };
        let percent = visual_fraction * 100.0;
        for part in children.iter_descendants(root) {
            let Ok((node, track, fill, centered_thumb, bounds_of_part)) = parts.get_mut(part) else {
                continue;
            };
            if track {
                update_position(
                    node,
                    Some(Val::Percent(percent)),
                    Some(Val::Percent(100.0 - percent)),
                    Some(segment_radius(percent == 0.0, true)),
                );
            } else if fill {
                update_position(
                    node,
                    None,
                    Some(Val::Percent(percent)),
                    split.then(|| segment_radius(true, percent == 100.0)),
                );
            } else if centered_thumb {
                update_position(node, Some(Val::Percent(percent)), None, None);
            } else if let (Some(track), Some(thumb)) = (bounds, bounds_of_part) {
                let available = (track.size().x - thumb.size().x).max(0.0) * track.inverse_scale_factor;
                update_position(node, Some(Val::Px(available * fraction)), None, None);
            }
        }
    }
}

fn apply_slider_value(
    event: bevy::ecs::observer::On<ValueChange<f32>>,
    sliders: Query<(&SliderValue, &SliderRange), With<SliderPresentation>>,
    mut commands: Commands,
) {
    if let Ok((value, range)) = sliders.get(event.source) {
        let next = range.clamp(event.value);
        if value.0 != next {
            commands.entity(event.source).insert(SliderValue(next));
        }
    }
}

pub(crate) fn install_presentation(app: &mut bevy::app::App) {
    if !app.is_plugin_added::<SliderPresentationPlugin>() {
        app.add_plugins(SliderPresentationPlugin);
    }
}

struct SliderPresentationPlugin;

impl Plugin for SliderPresentationPlugin {
    fn build(&self, app: &mut bevy::app::App) {
        super::slider_input::install(app);
        // Apply normalized business values before layout without letting the
        // active CSS skin overwrite the position.
        let geometry = update_slider_pos.before(UiSystems::Layout);
        #[cfg(feature = "design-system")]
        let geometry = geometry.after(bevy_flair::style::StyleSystems::ApplyComputedProperties);
        app.add_observer(apply_slider_value).add_systems(PostUpdate, geometry);
    }
}

pub struct SliderPlugin;

impl Plugin for SliderPlugin {
    fn build(&self, app: &mut bevy::app::App) {
        install_presentation(app);
        app.add_systems(
            PreUpdate,
            (update_slider_styles, update_slider_styles_remove).in_set(PickingSystems::Last),
        );
    }
}

#[cfg(test)]
mod tests {
    use bevy::ui::CornerRadius;
    use bevy::{
        app::App,
        camera::NormalizedRenderTarget,
        ecs::{
            hierarchy::Children,
            observer::On,
            query::{Has, With},
            system::{Query, ResMut},
        },
        math::Vec2,
        picking::{
            InteractionPlugin, Pickable, PickingPlugin,
            backend::{HitData, PointerHits},
            events::{PointerDragEnd, PointerDragStart, PointerPress, PointerRelease},
            pointer::{Location, PointerAction, PointerButton, PointerId, PointerInput},
        },
        prelude::{Entity, Resource, Window},
        window::WindowRef,
    };

    use super::{SliderProps, SliderThumb, SliderVariant, slider};
    use crate::controls::scroll::ScrollGestureCapture;

    #[test]
    fn pixel_snapped_track_does_not_dirty_layout_for_subpixel_value_updates() {
        use super::{SliderFill, SliderPixelSnap, SliderPresentation, update_slider_pos};
        use bevy::{
            prelude::{DetectChanges, Node, Val, children},
            ui::ComputedNode,
            ui_widgets::{SliderRange, SliderValue},
        };
        let mut app = App::new();
        app.add_systems(bevy::app::Update, update_slider_pos);
        let root = app
            .world_mut()
            .spawn((
                SliderPresentation,
                SliderPixelSnap,
                ComputedNode {
                    size: Vec2::new(600.0, 30.0),
                    ..Default::default()
                },
                SliderValue(10.0),
                SliderRange::new(0.0, 100.0),
                children![(SliderFill, Node::default())],
            ))
            .id();
        let fill = app.world().get::<Children>(root).unwrap()[0];
        app.update();
        let first_layout = app.world().entity(fill).get_ref::<Node>().unwrap().last_changed();
        app.world_mut().entity_mut(root).insert(SliderValue(10.04));
        app.update();
        assert_eq!(
            app.world().entity(fill).get_ref::<Node>().unwrap().last_changed(),
            first_layout
        );
        assert_eq!(app.world().get::<SliderValue>(root).unwrap().0, 10.04);

        app.world_mut().entity_mut(root).insert(SliderValue(10.12));
        app.update();
        assert_ne!(
            app.world().entity(fill).get_ref::<Node>().unwrap().last_changed(),
            first_layout
        );
        assert_eq!(
            app.world().get::<Node>(fill).unwrap().width,
            Val::Percent(61.0 / 600.0 * 100.0)
        );
    }

    #[test]
    fn track_and_fill_do_not_overlap_and_keep_only_outer_round_caps() {
        use super::{SliderFill, SliderTrack, update_slider_pos};
        use bevy::prelude::{DetectChanges, Node, Val};
        use bevy::ui_widgets::SliderValue;
        let mut app = App::new();
        app.add_systems(bevy::app::Update, update_slider_pos);
        let root = app
            .world_mut()
            .spawn(slider(
                SliderProps {
                    max: 100.0,
                    variant: SliderVariant::Progress,
                    ..Default::default()
                },
                (),
            ))
            .id();
        let track = app
            .world_mut()
            .query_filtered::<Entity, With<SliderTrack>>()
            .single(app.world())
            .unwrap();
        let fill = app
            .world_mut()
            .query_filtered::<Entity, With<SliderFill>>()
            .single(app.world())
            .unwrap();
        for pct in [0.0, 50.0, 100.0, 0.0] {
            app.world_mut().entity_mut(root).insert(SliderValue(pct));
            app.update();
            let track_node = app.world().get::<Node>(track).unwrap();
            let fill_node = app.world().get::<Node>(fill).unwrap();
            assert_eq!(track_node.left, Val::Percent(pct));
            assert_eq!(track_node.width, Val::Percent(100.0 - pct));
            assert_eq!(fill_node.width, Val::Percent(pct));
            assert_eq!(fill_node.border_radius.top_left, CornerRadius::from(Val::Px(2.0)));
            assert_eq!(track_node.border_radius.top_right, CornerRadius::from(Val::Px(2.0)));
            assert_eq!(
                fill_node.border_radius.top_right,
                CornerRadius::from(Val::Px(if pct == 100.0 { 2.0 } else { 0.0 }))
            );
            assert_eq!(
                track_node.border_radius.top_left,
                CornerRadius::from(Val::Px(if pct == 0.0 { 2.0 } else { 0.0 }))
            );
            app.world_mut().clear_trackers();
            app.world_mut().entity_mut(root).insert(SliderValue(pct));
            app.update();
            assert!(!app.world().entity(track).get_ref::<Node>().unwrap().is_changed());
            assert!(!app.world().entity(fill).get_ref::<Node>().unwrap().is_changed());
        }
    }

    #[derive(Resource, Default)]
    struct PointerEventCounts {
        press: usize,
        release: usize,
        drag_start: usize,
        drag_end: usize,
    }

    #[test]
    fn slider_bundle_includes_scroll_gesture_capture() {
        let mut app = App::new();
        let slider_entity = app.world_mut().spawn(slider(SliderProps::default(), ())).id();

        assert!(app.world().get::<ScrollGestureCapture>(slider_entity).is_some());
    }

    #[test]
    fn progress_slider_variant_also_includes_scroll_gesture_capture() {
        let mut app = App::new();
        let slider_entity = app
            .world_mut()
            .spawn(slider(
                SliderProps {
                    variant: SliderVariant::Progress,
                    ..Default::default()
                },
                (),
            ))
            .id();

        assert!(app.world().get::<ScrollGestureCapture>(slider_entity).is_some());
    }

    #[test]
    fn legacy_slider_cancel_releases_native_drag_without_final_value() {
        use bevy::{
            picking::{
                events::{Pointer, PointerCancel},
                hover::PointerCaptureMap,
            },
            prelude::*,
            ui::{Pressed, UiScale},
            ui_widgets::{SliderDragState, ValueChange},
        };
        #[derive(Resource, Default)]
        struct Finals(usize);
        let mut app = App::new();
        app.add_plugins((bevy::ui_widgets::SliderPlugin, super::SliderPlugin))
            .init_resource::<PointerCaptureMap>()
            .init_resource::<UiScale>()
            .init_resource::<Finals>()
            .add_observer(|event: On<ValueChange<f32>>, mut finals: ResMut<Finals>| {
                finals.0 += usize::from(event.is_final);
            });
        let window = app.world_mut().spawn(Window::default()).id();
        let entity = app.world_mut().spawn(slider(SliderProps::default(), ())).id();
        let pointer = Pointer::new(PointerId::Touch(42), pointer_location(window));
        app.world_mut().trigger(PointerPress {
            entity,
            pointer: pointer.clone(),
            button: PointerButton::Primary,
            hit: pointer_hit(window),
            count: 1,
        });
        app.world_mut().trigger(PointerDragStart {
            entity,
            pointer: pointer.clone(),
            button: PointerButton::Primary,
            hit: pointer_hit(window),
        });
        app.world_mut().flush();
        assert!(app.world().get::<SliderDragState>(entity).unwrap().dragging);
        assert!(app.world().resource::<PointerCaptureMap>().is_captured(&pointer.id));
        app.world_mut().trigger(PointerCancel {
            entity,
            pointer: pointer.clone(),
            hit: pointer_hit(window),
        });
        app.world_mut().flush();
        assert!(!app.world().get::<SliderDragState>(entity).unwrap().dragging);
        assert!(!app.world().resource::<PointerCaptureMap>().is_captured(&pointer.id));
        assert!(!app.world().entity(entity).contains::<Pressed>());
        assert_eq!(app.world().resource::<Finals>().0, 0);
    }

    #[test]
    fn slider_root_observers_receive_press_release_drag_start_and_drag_end() {
        let mut app = App::new();
        app.add_plugins((PickingPlugin, InteractionPlugin))
            .init_resource::<PointerEventCounts>()
            .add_observer(count_root_press)
            .add_observer(count_root_release)
            .add_observer(count_root_drag_start)
            .add_observer(count_root_drag_end);

        let window_entity = app.world_mut().spawn(Window::default()).id();
        let pointer_id = PointerId::Touch(42);
        app.world_mut().spawn(pointer_id);
        let slider_entity = app.world_mut().spawn(slider(SliderProps::default(), ())).id();
        app.update();

        let child_entity = pickable_thumb_child(&mut app, slider_entity);

        write_pointer_frame(
            &mut app,
            pointer_id,
            window_entity,
            child_entity,
            PointerAction::Press(PointerButton::Primary),
        );
        app.update();

        write_pointer_frame(
            &mut app,
            pointer_id,
            window_entity,
            child_entity,
            PointerAction::Move {
                delta: Vec2::new(12.0, 0.0),
            },
        );
        app.update();

        write_pointer_frame(
            &mut app,
            pointer_id,
            window_entity,
            child_entity,
            PointerAction::Release(PointerButton::Primary),
        );
        app.update();

        let counts = app.world().resource::<PointerEventCounts>();
        assert_eq!(counts.press, 1);
        assert_eq!(counts.release, 1);
        assert_eq!(counts.drag_start, 1);
        assert_eq!(counts.drag_end, 1);
    }

    fn count_root_press(
        mut ev: On<PointerPress>,
        captures: Query<(), With<ScrollGestureCapture>>,
        mut counts: ResMut<PointerEventCounts>,
    ) {
        if captures.contains(ev.entity) {
            counts.press += 1;
            ev.propagate(false);
        }
    }

    fn count_root_release(
        mut ev: On<PointerRelease>,
        captures: Query<(), With<ScrollGestureCapture>>,
        mut counts: ResMut<PointerEventCounts>,
    ) {
        if captures.contains(ev.entity) {
            counts.release += 1;
            ev.propagate(false);
        }
    }

    fn count_root_drag_start(
        mut ev: On<PointerDragStart>,
        captures: Query<(), With<ScrollGestureCapture>>,
        mut counts: ResMut<PointerEventCounts>,
    ) {
        if captures.contains(ev.entity) {
            counts.drag_start += 1;
            ev.propagate(false);
        }
    }

    fn count_root_drag_end(
        mut ev: On<PointerDragEnd>,
        captures: Query<(), With<ScrollGestureCapture>>,
        mut counts: ResMut<PointerEventCounts>,
    ) {
        if captures.contains(ev.entity) {
            counts.drag_end += 1;
            ev.propagate(false);
        }
    }

    fn pointer_location(window_entity: Entity) -> Location {
        Location {
            target: NormalizedRenderTarget::Window(WindowRef::Entity(window_entity).normalize(None).unwrap()),
            position: Vec2::ZERO,
        }
    }

    fn pointer_hit(camera_entity: Entity) -> HitData {
        HitData::new(camera_entity, 0.0, None, None)
    }

    fn write_pointer_frame(
        app: &mut App,
        pointer_id: PointerId,
        window_entity: Entity,
        target_entity: Entity,
        action: PointerAction,
    ) {
        let hit = pointer_hit(window_entity);
        app.world_mut()
            .write_message(PointerHits::new(pointer_id, vec![(target_entity, hit)], 0.0));
        app.world_mut()
            .write_message(PointerInput::new(pointer_id, pointer_location(window_entity), action));
    }

    fn pickable_thumb_child(app: &mut App, slider_entity: Entity) -> Entity {
        let slider_children = app.world().get::<Children>(slider_entity).unwrap().to_vec();
        let mut child_q = app.world_mut().query::<(Entity, Has<SliderThumb>, Option<&Pickable>)>();

        let mut thumb_entity = None;
        for child in slider_children {
            let (entity, is_thumb, pickable) = child_q.get(app.world(), child).unwrap();
            if is_thumb {
                assert!(!matches!(pickable, Some(&Pickable::IGNORE)));
                thumb_entity = Some(entity);
            } else {
                assert!(matches!(pickable, Some(&Pickable::IGNORE)));
            }
        }

        thumb_entity.expect("slider thumb child should be pickable")
    }
}
