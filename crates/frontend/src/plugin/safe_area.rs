//! Safe Area Insets 插件
//!
//! 从平台层获取安全区域信息（Android 状态栏/导航栏高度与刘海/挖孔四边区域），
//! 转换为逻辑像素并通过 Bevy Resource 提供给 UI 系统。
//!
//! 数据流：Android JNI → device_name 静态缓存 → poll → SafeAreaInsets Resource → UI padding

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use bevy::prelude::*;
use bevy::ui::{ComputedUiRenderTargetInfo, UiSystems};
use bevy::window::PrimaryWindow;
use lianyin_device_name::SafeAreaInsetPixels;
use ui_widget::{
    TOAST_VIEWPORT_MARGIN, ToastContainer, ToastItem,
    design_system::{OverlayViewportInsets, translate_ui_subtree},
};

pub(crate) const SAFE_AREA_OBSERVATION_TIMEOUT: Duration = Duration::from_millis(2_000);

/// Software keyboard's bottom occlusion in UI logical pixels. Kept separate
/// from structural insets so opening the keyboard does not resize page chrome.
#[derive(Resource, Default, Debug, Clone, Copy, PartialEq)]
pub(crate) struct KeyboardOcclusion(pub f32);

/// Existing bottom actions a notification should clear. Foreground surfaces
/// take precedence over the ordinary shell retained under them.
#[derive(Component, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum ToastAnchor {
    Shell,
    Player,
    SetupFooter,
}

/// Safe Area Insets（逻辑像素）。
/// Android 端由 WindowInsets 按来源驱动更新，桌面端始终为四边 0 且 initialized。
#[derive(Resource, Default, Debug, Clone, Copy, PartialEq)]
pub struct SafeAreaInsets {
    pub structural_top: f32,
    pub structural_right: f32,
    pub structural_bottom: f32,
    pub structural_left: f32,
    pub navigation_top: f32,
    pub navigation_right: f32,
    pub navigation_bottom: f32,
    pub navigation_left: f32,
    pub gesture_top: f32,
    pub gesture_right: f32,
    pub gesture_bottom: f32,
    pub gesture_left: f32,
    pub generation: u64,
    pub initialized: bool,
}

impl SafeAreaInsets {
    /// Physical occlusion in UI units. Only floating surfaces avoid the keyboard.
    pub(crate) fn system_edges(&self) -> OverlayViewportInsets {
        if !self.initialized {
            return default();
        }
        OverlayViewportInsets {
            top: self.structural_top.max(self.navigation_top),
            right: self.structural_right.max(self.navigation_right),
            bottom: self.structural_bottom.max(self.navigation_bottom),
            left: self.structural_left.max(self.navigation_left),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SafeAreaObservationStatus {
    Unknown,
    Current,
    Stale,
    Degraded,
}

#[derive(Resource, Debug, Clone)]
pub struct SafeAreaObservationState {
    pub status: SafeAreaObservationStatus,
    pub generation: u64,
    pub pending_since_seconds: Option<f32>,
    pub warned_generation: Option<u64>,
    pub degraded_generation: Option<u64>,
}

impl Default for SafeAreaObservationState {
    fn default() -> Self {
        Self {
            status: SafeAreaObservationStatus::Unknown,
            generation: 0,
            pending_since_seconds: None,
            warned_generation: None,
            degraded_generation: None,
        }
    }
}

pub(crate) type SafeAreaProviderFn = Arc<dyn Fn() -> SafeAreaInsetPixels + Send + Sync + 'static>;

#[derive(Resource, Clone)]
pub(crate) struct SafeAreaProvider(pub(crate) SafeAreaProviderFn);

impl SafeAreaProvider {
    pub(crate) fn new(f: impl Fn() -> SafeAreaInsetPixels + Send + Sync + 'static) -> Self {
        Self(Arc::new(f))
    }

    fn get(&self) -> SafeAreaInsetPixels {
        (self.0)()
    }
}

impl FromWorld for SafeAreaProvider {
    fn from_world(_world: &mut World) -> Self {
        Self::new(lianyin_device_name::safe_area_insets)
    }
}

#[derive(Resource, Clone)]
pub(crate) struct SafeAreaObservationClock(Arc<dyn Fn() -> Duration + Send + Sync + 'static>);

impl SafeAreaObservationClock {
    pub(crate) fn new(f: impl Fn() -> Duration + Send + Sync + 'static) -> Self {
        Self(Arc::new(f))
    }

    fn now(&self) -> Duration {
        (self.0)()
    }
}

impl FromWorld for SafeAreaObservationClock {
    fn from_world(_world: &mut World) -> Self {
        let started = Instant::now();
        Self::new(move || started.elapsed())
    }
}

#[derive(Component)]
pub(crate) struct SafeAreaTopSpacer;

#[derive(Component)]
pub(crate) struct SafeAreaBottomSpacer;

#[derive(Component)]
pub(crate) struct SafeAreaFrame;

#[derive(Component, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[allow(dead_code)]
pub(crate) enum SafeAreaFrameInsetSource {
    #[default]
    StructuralOnly,
    StructuralAndNavigationSides,
    /// Full-bleed page paints the window and applies its own content insets.
    ContentManaged,
}

#[derive(Component)]
pub(crate) struct SafeAreaObservationGate;

pub(crate) fn safe_area_top_spacer(height: f32) -> impl Bundle {
    (
        SafeAreaTopSpacer,
        Node {
            width: Val::Percent(100.0),
            height: Val::Px(height),
            flex_shrink: 0.0,
            ..default()
        },
    )
}

pub(crate) fn safe_area_bottom_spacer(height: f32) -> impl Bundle {
    (
        SafeAreaBottomSpacer,
        Node {
            width: Val::Percent(100.0),
            height: Val::Px(height),
            flex_shrink: 0.0,
            ..default()
        },
    )
}

pub struct SafeAreaPlugin;

impl Plugin for SafeAreaPlugin {
    fn build(&self, app: &mut App) {
        #[cfg(target_os = "ios")]
        app.insert_non_send(super::ios::IosMainThread::default());
        app.init_resource::<UiScale>()
            .init_resource::<KeyboardOcclusion>()
            .init_resource::<OverlayViewportInsets>()
            .init_resource::<SafeAreaInsets>()
            .init_resource::<SafeAreaObservationState>()
            .init_resource::<SafeAreaProvider>()
            .init_resource::<SafeAreaObservationClock>()
            .add_systems(PreUpdate, poll_safe_area_insets.after(bevy::input::InputSystems))
            .add_systems(Update, (apply_safe_area_layout, sync_overlay_insets))
            .add_systems(
                PostUpdate,
                (
                    fit_toast_viewport.before(UiSystems::Layout),
                    position_toasts
                        .after(UiSystems::Layout)
                        .after(bevy::camera::visibility::VisibilitySystems::VisibilityPropagate)
                        .before(UiSystems::Clipping),
                ),
            );
    }
}

/// 轮询平台 Safe Area 数据，按系统 DPI 与应用缩放转换为 UI 逻辑像素。
fn poll_safe_area_insets(
    provider: Res<SafeAreaProvider>,
    clock: Res<SafeAreaObservationClock>,
    mut insets: ResMut<SafeAreaInsets>,
    mut observation: ResMut<SafeAreaObservationState>,
    windows: Query<&Window, With<PrimaryWindow>>,
    ui_scale: Res<UiScale>,
    #[cfg(target_os = "ios")] mut main_thread: NonSendMut<super::ios::IosMainThread>,
    #[cfg(any(target_os = "ios", target_os = "android"))] mut keyboard: ResMut<KeyboardOcclusion>,
    #[cfg(any(target_os = "ios", target_os = "android"))] touches: Res<Touches>,
    #[cfg(any(target_os = "ios", target_os = "android"))] mouse: Res<ButtonInput<MouseButton>>,
    #[cfg(target_os = "ios")] ios_windows: Query<
        (Entity, &Window, &bevy::window::RawHandleWrapper),
        With<PrimaryWindow>,
    >,
) {
    #[cfg(not(target_os = "ios"))]
    let pixels = provider.get();
    #[cfg(target_os = "ios")]
    let pixels = ios_windows.single().map_or_else(
        |_| SafeAreaInsetPixels::default(),
        |(entity, window, handle)| super::ios::safe_area(&mut main_thread, entity, window, handle),
    );
    if pixels.generation < insets.generation {
        debug!(
            current_generation = insets.generation,
            stale_generation = pixels.generation,
            "Ignored stale safe area insets"
        );
        return;
    }

    let scale_factor = windows.single().map(|w| w.scale_factor()).unwrap_or(1.0) * ui_scale.0;
    #[cfg(any(target_os = "ios", target_os = "android"))]
    {
        // A hidden UIKit guide reports the home-indicator inset.
        let bottom = pixels.structural_bottom.max(pixels.navigation_bottom);
        let observed = if pixels.keyboard_bottom - bottom > 0.5 * scale_factor {
            pixels.keyboard_bottom / scale_factor
        } else {
            0.0
        };
        // Blurring an input can dismiss the keyboard on pointer-down.
        // Keep the action target in place through pointer-up so the same tap
        // can activate it; release the retained inset on the following frame.
        let pointer_active = touches.iter().next().is_some()
            || touches.any_just_released()
            || mouse.pressed(MouseButton::Left)
            || mouse.just_released(MouseButton::Left);
        if !(observed < keyboard.0 && pointer_active) && (keyboard.0 - observed).abs() > 0.5 {
            keyboard.0 = observed;
        }
    }

    if !pixels.observed {
        if pixels.generation != insets.generation {
            insets.structural_top = 0.0;
            insets.structural_right = 0.0;
            insets.structural_bottom = 0.0;
            insets.structural_left = 0.0;
            insets.navigation_top = 0.0;
            insets.navigation_right = 0.0;
            insets.navigation_bottom = 0.0;
            insets.navigation_left = 0.0;
            insets.gesture_top = 0.0;
            insets.gesture_right = 0.0;
            insets.gesture_bottom = 0.0;
            insets.gesture_left = 0.0;
            insets.generation = pixels.generation;
            insets.initialized = false;
            observation.status = SafeAreaObservationStatus::Stale;
            observation.generation = pixels.generation;
            observation.pending_since_seconds = Some(clock.now().as_secs_f32());
            observation.warned_generation = None;
            observation.degraded_generation = None;
        }

        maybe_enter_degraded(&mut insets, &mut observation, pixels, clock.now());
        return;
    }

    let structural_top = pixels.structural_top / scale_factor;
    let structural_right = pixels.structural_right / scale_factor;
    let structural_bottom = pixels.structural_bottom / scale_factor;
    let structural_left = pixels.structural_left / scale_factor;
    let navigation_top = pixels.navigation_top / scale_factor;
    let navigation_right = pixels.navigation_right / scale_factor;
    let navigation_bottom = pixels.navigation_bottom / scale_factor;
    let navigation_left = pixels.navigation_left / scale_factor;
    let gesture_top = pixels.gesture_top / scale_factor;
    let gesture_right = pixels.gesture_right / scale_factor;
    let gesture_bottom = pixels.gesture_bottom / scale_factor;
    let gesture_left = pixels.gesture_left / scale_factor;

    let generation_changed = pixels.generation != insets.generation;
    let changed = generation_changed
        || !insets.initialized
        || (insets.structural_top - structural_top).abs() > 0.5
        || (insets.structural_right - structural_right).abs() > 0.5
        || (insets.structural_bottom - structural_bottom).abs() > 0.5
        || (insets.structural_left - structural_left).abs() > 0.5
        || (insets.navigation_top - navigation_top).abs() > 0.5
        || (insets.navigation_right - navigation_right).abs() > 0.5
        || (insets.navigation_bottom - navigation_bottom).abs() > 0.5
        || (insets.navigation_left - navigation_left).abs() > 0.5
        || (insets.gesture_top - gesture_top).abs() > 0.5
        || (insets.gesture_right - gesture_right).abs() > 0.5
        || (insets.gesture_bottom - gesture_bottom).abs() > 0.5
        || (insets.gesture_left - gesture_left).abs() > 0.5;

    if changed {
        info!(
            generation = pixels.generation,
            structural_top_px = pixels.structural_top,
            structural_right_px = pixels.structural_right,
            structural_bottom_px = pixels.structural_bottom,
            structural_left_px = pixels.structural_left,
            navigation_top_px = pixels.navigation_top,
            navigation_right_px = pixels.navigation_right,
            navigation_bottom_px = pixels.navigation_bottom,
            navigation_left_px = pixels.navigation_left,
            gesture_top_px = pixels.gesture_top,
            gesture_right_px = pixels.gesture_right,
            gesture_bottom_px = pixels.gesture_bottom,
            gesture_left_px = pixels.gesture_left,
            scale_factor,
            structural_top,
            structural_right,
            structural_bottom,
            structural_left,
            navigation_top,
            navigation_right,
            navigation_bottom,
            navigation_left,
            gesture_top,
            gesture_right,
            gesture_bottom,
            gesture_left,
            "Safe area insets updated"
        );
        insets.structural_top = structural_top;
        insets.structural_right = structural_right;
        insets.structural_bottom = structural_bottom;
        insets.structural_left = structural_left;
        insets.navigation_top = navigation_top;
        insets.navigation_right = navigation_right;
        insets.navigation_bottom = navigation_bottom;
        insets.navigation_left = navigation_left;
        insets.gesture_top = gesture_top;
        insets.gesture_right = gesture_right;
        insets.gesture_bottom = gesture_bottom;
        insets.gesture_left = gesture_left;
        insets.generation = pixels.generation;
        insets.initialized = true;
    }

    if observation.status != SafeAreaObservationStatus::Current {
        observation.status = SafeAreaObservationStatus::Current;
    }
    if observation.generation != pixels.generation {
        observation.generation = pixels.generation;
    }
    if observation.pending_since_seconds.is_some() {
        observation.pending_since_seconds = None;
    }
    if observation.warned_generation.is_some() {
        observation.warned_generation = None;
    }
    if observation.degraded_generation.is_some() {
        observation.degraded_generation = None;
    }
}

fn maybe_enter_degraded(
    insets: &mut SafeAreaInsets,
    observation: &mut SafeAreaObservationState,
    pixels: SafeAreaInsetPixels,
    now: Duration,
) {
    let Some(pending_since_seconds) = observation.pending_since_seconds else {
        return;
    };
    let pending_since = Duration::from_secs_f32(pending_since_seconds);
    if now.saturating_sub(pending_since) < SAFE_AREA_OBSERVATION_TIMEOUT {
        return;
    }

    if observation.warned_generation != Some(insets.generation) {
        warn!(
            generation = insets.generation,
            provider_generation = pixels.generation,
            provider_observed = pixels.observed,
            structural_top_px = pixels.structural_top,
            structural_right_px = pixels.structural_right,
            structural_bottom_px = pixels.structural_bottom,
            structural_left_px = pixels.structural_left,
            navigation_top_px = pixels.navigation_top,
            navigation_right_px = pixels.navigation_right,
            navigation_bottom_px = pixels.navigation_bottom,
            navigation_left_px = pixels.navigation_left,
            gesture_top_px = pixels.gesture_top,
            gesture_right_px = pixels.gesture_right,
            gesture_bottom_px = pixels.gesture_bottom,
            gesture_left_px = pixels.gesture_left,
            status = ?observation.status,
            "Safe area observation timed out; entering degraded mode"
        );
    }
    observation.status = SafeAreaObservationStatus::Degraded;
    observation.warned_generation = Some(insets.generation);
    observation.degraded_generation = Some(insets.generation);
    insets.initialized = true;
}

pub(crate) fn effective_insets(insets: &SafeAreaInsets, observation: &SafeAreaObservationState) -> SafeAreaInsets {
    match observation.status {
        SafeAreaObservationStatus::Current | SafeAreaObservationStatus::Degraded if insets.initialized => *insets,
        _ => SafeAreaInsets {
            generation: insets.generation,
            ..default()
        },
    }
}

fn sync_overlay_insets(
    insets: Res<SafeAreaInsets>,
    observation: Res<SafeAreaObservationState>,
    keyboard: Res<KeyboardOcclusion>,
    mut overlay: ResMut<OverlayViewportInsets>,
) {
    let mut edges = effective_insets(&insets, &observation).system_edges();
    edges.bottom = edges.bottom.max(keyboard.0);
    overlay.set_if_neq(edges);
}

fn fit_toast_viewport(edges: Res<OverlayViewportInsets>, mut toast_containers: Query<&mut Node, With<ToastContainer>>) {
    let left = px(edges.left + TOAST_VIEWPORT_MARGIN);
    let right = px(edges.right + TOAST_VIEWPORT_MARGIN);
    let bottom = px(edges.bottom + TOAST_VIEWPORT_MARGIN);
    for mut node in &mut toast_containers {
        if (node.left, node.right, node.bottom) != (left, right, bottom) {
            node.left = left;
            node.right = right;
            node.bottom = bottom;
        }
    }
}

fn position_toasts(
    toasts: Query<(&Node, &ComputedUiRenderTargetInfo), (With<ToastContainer>, With<Children>)>,
    anchors: Query<(Entity, &ToastAnchor, &ComputedNode, &InheritedVisibility)>,
    children: Query<&Children, With<Node>>,
    mut items: Query<(Entity, &ComputedNode, &mut UiTransform), With<ToastItem>>,
    mut transforms: ParamSet<(Query<&UiGlobalTransform>, Query<&mut UiGlobalTransform>)>,
) {
    let Ok((node, target)) = toasts.single() else {
        return;
    };
    let scale = target.scale_factor();
    let viewport = target.physical_size().as_vec2();
    let (Val::Px(left), Val::Px(right), Val::Px(bottom)) = (node.left, node.right, node.bottom) else {
        return;
    };
    let safe_right = viewport.x - right * scale;
    let safe_bottom = viewport.y - bottom * scale;
    let geometry = transforms.p0();
    let anchor = anchors
        .iter()
        .filter(|(_, _, node, visible)| visible.get() && node.size().min_element() > 0.0)
        .filter_map(|(entity, kind, node, _)| {
            let center = geometry.get(entity).ok()?.translation;
            let bounds = Rect::from_center_size(center, node.size());
            (bounds.max.y > 0.0 && bounds.min.y < viewport.y).then_some((*kind, bounds))
        })
        .max_by(|(left_kind, left), (right_kind, right)| {
            left_kind
                .cmp(right_kind)
                .then_with(|| right.min.y.total_cmp(&left.min.y))
        });
    // Flex places each message against the safe right edge. A shared vertical
    // offset preserves stacking. In the player, center each intrinsic width.
    let bottom = anchor.map_or(safe_bottom, |(_, bounds)| {
        (bounds.min.y - 12.0 * scale).min(safe_bottom)
    });
    let mut transforms = transforms.p1();
    for (item, size, mut local) in &mut items {
        let width = size.size().x;
        let right = anchor.map_or(safe_right, |(kind, bounds)| {
            let right = if kind == ToastAnchor::Player {
                bounds.center().x + width * 0.5
            } else {
                bounds.max.x
            };
            right.max(left * scale + width).min(safe_right)
        });
        let offset = Vec2::new(right - safe_right, bottom - safe_bottom);
        let delta = offset
            - local
                .translation
                .resolve(scale, size.size(), viewport, size.em_size, size.rem_size);
        if delta.length_squared() < 0.25 {
            continue;
        }
        local.translation = Val2::px(offset.x / scale, offset.y / scale);
        translate_ui_subtree(item, delta, &children, &mut transforms);
    }
}

pub(crate) fn apply_safe_area_layout(
    insets: Res<SafeAreaInsets>,
    observation: Res<SafeAreaObservationState>,
    mut top_spacers: Query<
        &mut Node,
        (
            With<SafeAreaTopSpacer>,
            Without<SafeAreaBottomSpacer>,
            Without<SafeAreaFrame>,
        ),
    >,
    mut bottom_spacers: Query<
        &mut Node,
        (
            With<SafeAreaBottomSpacer>,
            Without<SafeAreaTopSpacer>,
            Without<SafeAreaFrame>,
        ),
    >,
    mut frames: Query<
        (&mut Node, Option<&SafeAreaFrameInsetSource>),
        (
            With<SafeAreaFrame>,
            Without<SafeAreaTopSpacer>,
            Without<SafeAreaBottomSpacer>,
        ),
    >,
    mut gates: Query<&mut Visibility, With<SafeAreaObservationGate>>,
) {
    let effective = effective_insets(&insets, &observation);
    for mut node in &mut top_spacers {
        let height = Val::Px(effective.structural_top);
        if node.height != height {
            node.height = height;
        }
    }
    for mut node in &mut bottom_spacers {
        let height = Val::Px(effective.structural_bottom);
        if node.height != height {
            node.height = height;
        }
    }
    let edges = effective.system_edges();
    for (mut node, source) in &mut frames {
        let source = source.copied().unwrap_or_default();
        let (left, right) = match source {
            SafeAreaFrameInsetSource::ContentManaged => (0.0, 0.0),
            SafeAreaFrameInsetSource::StructuralOnly => (effective.structural_left, effective.structural_right),
            SafeAreaFrameInsetSource::StructuralAndNavigationSides => (edges.left, edges.right),
        };
        let left = Val::Px(left);
        if node.padding.left != left {
            node.padding.left = left;
        }
        let right = Val::Px(right);
        if node.padding.right != right {
            node.padding.right = right;
        }
    }

    let visible = matches!(
        observation.status,
        SafeAreaObservationStatus::Current | SafeAreaObservationStatus::Degraded
    ) && insets.initialized;
    let target_visibility = if visible {
        Visibility::Inherited
    } else {
        Visibility::Hidden
    };
    for mut visibility in &mut gates {
        if *visibility != target_visibility {
            *visibility = target_visibility;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::app::Main;
    use bevy::ecs::change_detection::DetectChanges;
    use bevy::state::app::StatesPlugin;
    use bevy::time::TimeUpdateStrategy;
    use lianyin_device_name::SafeAreaInsetPixels;
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    };
    use std::time::Duration;

    #[derive(Clone)]
    struct TestSafeAreaFeed {
        values: Arc<Mutex<Vec<SafeAreaInsetPixels>>>,
        last: Arc<Mutex<SafeAreaInsetPixels>>,
    }

    impl TestSafeAreaFeed {
        fn new(values: Vec<SafeAreaInsetPixels>) -> Self {
            Self {
                values: Arc::new(Mutex::new(values)),
                last: Arc::new(Mutex::new(SafeAreaInsetPixels::default())),
            }
        }

        fn provider(&self) -> SafeAreaProvider {
            let values = self.values.clone();
            let last = self.last.clone();
            SafeAreaProvider::new(move || {
                let mut values = values.lock().expect("feed lock");
                if !values.is_empty() {
                    let next = values.remove(0);
                    *last.lock().expect("last lock") = next;
                    next
                } else {
                    *last.lock().expect("last lock")
                }
            })
        }
    }

    fn pixels(generation: u64, observed: bool, top: f32, right: f32, bottom: f32, left: f32) -> SafeAreaInsetPixels {
        SafeAreaInsetPixels {
            structural_top: top,
            structural_right: right,
            structural_bottom: bottom,
            structural_left: left,
            generation,
            observed,
            ..Default::default()
        }
    }

    fn all_source_pixels(
        generation: u64,
        observed: bool,
        structural: (f32, f32, f32, f32),
        navigation: (f32, f32, f32, f32),
        gesture: (f32, f32, f32, f32),
    ) -> SafeAreaInsetPixels {
        SafeAreaInsetPixels {
            structural_top: structural.0,
            structural_right: structural.1,
            structural_bottom: structural.2,
            structural_left: structural.3,
            navigation_top: navigation.0,
            navigation_right: navigation.1,
            navigation_bottom: navigation.2,
            navigation_left: navigation.3,
            gesture_top: gesture.0,
            gesture_right: gesture.1,
            gesture_bottom: gesture.2,
            gesture_left: gesture.3,
            keyboard_bottom: 0.0,
            generation,
            observed,
        }
    }

    fn safe_area_test_app(feed: TestSafeAreaFeed) -> App {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins);
        app.insert_resource(feed.provider());
        app.add_plugins(SafeAreaPlugin);
        app
    }

    fn set_clock(app: &mut App, millis: Arc<AtomicU64>) {
        app.insert_resource(SafeAreaObservationClock::new(move || {
            Duration::from_millis(millis.load(Ordering::SeqCst))
        }));
    }

    fn spawn_window(app: &mut App, scale_factor: f32) {
        let mut window = Window::default();
        window.resolution.set_scale_factor(scale_factor);
        app.world_mut().spawn((window, PrimaryWindow));
    }

    #[test]
    fn safe_area_layout_updates_all_top_and_bottom_spacers() {
        let mut app = safe_area_test_app(TestSafeAreaFeed::new(vec![pixels(1, true, 12.0, 0.0, 34.0, 0.0)]));
        let top_a = app.world_mut().spawn(safe_area_top_spacer(0.0)).id();
        let top_b = app.world_mut().spawn(safe_area_top_spacer(0.0)).id();
        let bottom_a = app.world_mut().spawn(safe_area_bottom_spacer(0.0)).id();
        let bottom_b = app.world_mut().spawn(safe_area_bottom_spacer(0.0)).id();

        app.update();

        for entity in [top_a, top_b] {
            assert_eq!(
                app.world().get::<Node>(entity).map(|node| node.height),
                Some(Val::Px(12.0))
            );
        }
        for entity in [bottom_a, bottom_b] {
            assert_eq!(
                app.world().get::<Node>(entity).map(|node| node.height),
                Some(Val::Px(34.0))
            );
        }
    }

    #[test]
    fn toast_fallback_stays_at_bottom_as_insets_become_available() {
        let mut app = safe_area_test_app(TestSafeAreaFeed::new(vec![
            pixels(1, false, 0.0, 0.0, 0.0, 0.0),
            pixels(1, true, 12.0, 0.0, 24.0, 0.0),
        ]));
        app.add_plugins(ui_widget::ToastPlugin);

        app.update();

        let toast = app
            .world_mut()
            .query_filtered::<Entity, With<ui_widget::ToastContainer>>()
            .single(app.world())
            .expect("single toast container");
        let node = app.world().get::<Node>(toast).unwrap();
        assert_eq!((node.top, node.bottom), (Val::Auto, px(16)));

        app.update();

        let node = app.world().get::<Node>(toast).unwrap();
        assert_eq!((node.top, node.bottom), (Val::Auto, px(40)));
    }

    #[test]
    fn toast_clears_the_current_actions_and_keyboard_in_the_same_layout_pass() {
        let mut app = crate::router_setup::test_support::normal_ui_layout_app_with_widgets();
        let feed = TestSafeAreaFeed::new(vec![pixels(1, true, 12.0, 0.0, 24.0, 0.0)]);
        app.insert_resource(feed.provider()).add_plugins(SafeAreaPlugin);
        let world = app.world_mut();
        let camera = world.query_filtered::<Entity, With<Camera2d>>().single(world).unwrap();
        world.entity_mut(camera).insert(bevy::ui::IsDefaultUiCamera);
        let mut anchor = |kind, bottom, height| {
            app.world_mut()
                .spawn((
                    kind,
                    Node {
                        position_type: PositionType::Absolute,
                        left: px(100),
                        width: px(600),
                        bottom: px(bottom),
                        height: px(height),
                        ..default()
                    },
                    Visibility::Hidden,
                ))
                .id()
        };
        let navigation = anchor(ToastAnchor::Shell, 16, 44);
        let playback = anchor(ToastAnchor::Shell, 72, 68);
        let fullscreen = anchor(ToastAnchor::Player, 12, 58);
        let guide = anchor(ToastAnchor::SetupFooter, 24, 64);
        app.finish();
        app.cleanup();
        app.update();
        let root = app
            .world_mut()
            .query_filtered::<Entity, With<ToastContainer>>()
            .single(app.world())
            .unwrap();
        app.world_mut()
            .trigger(ui_widget::ShowToast::info("This message is wider than the one below"));
        app.world_mut().trigger(ui_widget::ShowToast::info("Saved"));
        app.update();
        let item = app.world().get::<Children>(root).unwrap()[1];
        let bottom_right = |app: &App| {
            app.world().get::<UiGlobalTransform>(item).unwrap().translation
                + app.world().get::<ComputedNode>(item).unwrap().size() * 0.5
        };
        assert_eq!(bottom_right(&app), Vec2::new(784.0, 560.0));

        for (entity, expected) in [
            (navigation, Vec2::new(700.0, 528.0)),
            (playback, Vec2::new(700.0, 448.0)),
            (fullscreen, Vec2::new(400.0, 518.0)),
            (guide, Vec2::new(700.0, 500.0)),
        ] {
            app.world_mut().entity_mut(entity).insert(Visibility::Visible);
            app.update();
            if entity == fullscreen {
                for toast in app.world().get::<Children>(root).unwrap().iter() {
                    assert_eq!(
                        app.world().get::<UiGlobalTransform>(toast).unwrap().translation.x,
                        expected.x
                    );
                }
                assert_eq!(bottom_right(&app).y, expected.y);
            } else {
                assert_eq!(bottom_right(&app), expected);
            }
        }

        app.insert_resource(KeyboardOcclusion(220.0));
        app.update();
        assert_eq!(bottom_right(&app), Vec2::new(700.0, 364.0));
        app.update();
        assert_eq!(bottom_right(&app), Vec2::new(700.0, 364.0));

        for entity in [navigation, playback, fullscreen, guide] {
            app.world_mut().entity_mut(entity).insert(Visibility::Hidden);
        }
        app.update();
        assert_eq!(bottom_right(&app), Vec2::new(784.0, 364.0));
    }

    #[test]
    fn safe_area_layout_applies_left_right_padding_to_all_frames() {
        let mut app = safe_area_test_app(TestSafeAreaFeed::new(vec![pixels(1, true, 0.0, 22.0, 0.0, 11.0)]));
        let frame_a = app.world_mut().spawn((SafeAreaFrame, Node::default())).id();
        let frame_b = app.world_mut().spawn((SafeAreaFrame, Node::default())).id();

        app.update();

        for entity in [frame_a, frame_b] {
            let node = app.world().get::<Node>(entity).expect("frame node");
            assert_eq!(node.padding.left, Val::Px(11.0));
            assert_eq!(node.padding.right, Val::Px(22.0));
        }
    }

    #[test]
    fn safe_area_frame_updater_uses_structural_sides_by_default() {
        let mut app = safe_area_test_app(TestSafeAreaFeed::new(vec![all_source_pixels(
            1,
            true,
            (0.0, 22.0, 0.0, 11.0),
            (0.0, 44.0, 0.0, 33.0),
            (0.0, 0.0, 0.0, 0.0),
        )]));
        let frame = app.world_mut().spawn((SafeAreaFrame, Node::default())).id();

        app.update();

        let node = app.world().get::<Node>(frame).expect("frame node");
        assert_eq!(node.padding.left, Val::Px(11.0));
        assert_eq!(node.padding.right, Val::Px(22.0));
    }

    #[test]
    fn safe_area_frame_updater_can_consume_navigation_sides() {
        let mut app = safe_area_test_app(TestSafeAreaFeed::new(vec![all_source_pixels(
            1,
            true,
            (0.0, 22.0, 0.0, 11.0),
            (0.0, 44.0, 0.0, 33.0),
            (0.0, 0.0, 0.0, 0.0),
        )]));
        let frame = app
            .world_mut()
            .spawn((
                SafeAreaFrame,
                SafeAreaFrameInsetSource::StructuralAndNavigationSides,
                Node::default(),
            ))
            .id();

        app.update();

        let node = app.world().get::<Node>(frame).expect("frame node");
        assert_eq!(node.padding.left, Val::Px(33.0));
        assert_eq!(node.padding.right, Val::Px(44.0));
    }

    #[test]
    fn safe_area_frame_updater_preserves_top_bottom_padding() {
        let mut app = safe_area_test_app(TestSafeAreaFeed::new(vec![pixels(1, true, 10.0, 22.0, 30.0, 11.0)]));
        let frame = app
            .world_mut()
            .spawn((
                SafeAreaFrame,
                Node {
                    padding: UiRect {
                        top: Val::Px(7.0),
                        bottom: Val::Px(9.0),
                        ..Default::default()
                    },
                    ..Default::default()
                },
            ))
            .id();

        app.update();

        let node = app.world().get::<Node>(frame).expect("frame node");
        assert_eq!(node.padding.top, Val::Px(7.0));
        assert_eq!(node.padding.bottom, Val::Px(9.0));
        assert_eq!(node.padding.left, Val::Px(11.0));
        assert_eq!(node.padding.right, Val::Px(22.0));
    }

    #[test]
    fn safe_area_observation_gate_becomes_visible_after_initialized() {
        let mut app = safe_area_test_app(TestSafeAreaFeed::new(vec![
            pixels(1, false, 0.0, 0.0, 0.0, 0.0),
            pixels(1, true, 0.0, 0.0, 0.0, 0.0),
        ]));
        let gate = app
            .world_mut()
            .spawn((SafeAreaObservationGate, Visibility::Hidden))
            .id();

        app.update();
        assert_eq!(app.world().get::<Visibility>(gate), Some(&Visibility::Hidden));

        app.update();
        assert_eq!(app.world().get::<Visibility>(gate), Some(&Visibility::Inherited));
    }

    #[test]
    fn poll_safe_area_does_not_initialize_before_platform_observed() {
        let mut app = safe_area_test_app(TestSafeAreaFeed::new(vec![pixels(1, false, 10.0, 20.0, 30.0, 40.0)]));

        app.update();

        let insets = app.world().resource::<SafeAreaInsets>();
        assert!(!insets.initialized);
        assert_eq!(insets.generation, 1);
        assert_eq!(
            (
                insets.structural_top,
                insets.structural_right,
                insets.structural_bottom,
                insets.structural_left,
            ),
            (0.0, 0.0, 0.0, 0.0)
        );
        assert_eq!(
            app.world().resource::<SafeAreaObservationState>().status,
            SafeAreaObservationStatus::Stale
        );
    }

    #[test]
    fn poll_safe_area_marks_initialized_when_observed_insets_are_zero() {
        let mut app = safe_area_test_app(TestSafeAreaFeed::new(vec![pixels(1, true, 0.0, 0.0, 0.0, 0.0)]));

        app.update();

        let insets = app.world().resource::<SafeAreaInsets>();
        assert!(insets.initialized);
        assert_eq!(insets.generation, 1);
        assert_eq!(
            app.world().resource::<SafeAreaObservationState>().status,
            SafeAreaObservationStatus::Current
        );
    }

    #[test]
    fn poll_safe_area_resets_initialized_for_new_unobserved_generation() {
        let mut app = safe_area_test_app(TestSafeAreaFeed::new(vec![
            pixels(1, true, 10.0, 20.0, 30.0, 40.0),
            pixels(2, false, 1.0, 2.0, 3.0, 4.0),
        ]));

        app.update();
        assert!(app.world().resource::<SafeAreaInsets>().initialized);

        app.update();

        let insets = app.world().resource::<SafeAreaInsets>();
        assert!(!insets.initialized);
        assert_eq!(insets.generation, 2);
        assert_eq!(
            (
                insets.structural_top,
                insets.structural_right,
                insets.structural_bottom,
                insets.structural_left,
            ),
            (0.0, 0.0, 0.0, 0.0)
        );
    }

    #[test]
    fn safe_area_unobserved_generation_resets_all_source_fields() {
        let mut app = safe_area_test_app(TestSafeAreaFeed::new(vec![
            all_source_pixels(
                1,
                true,
                (10.0, 20.0, 30.0, 40.0),
                (1.0, 2.0, 3.0, 4.0),
                (5.0, 6.0, 7.0, 8.0),
            ),
            all_source_pixels(
                2,
                false,
                (100.0, 200.0, 300.0, 400.0),
                (10.0, 20.0, 30.0, 40.0),
                (50.0, 60.0, 70.0, 80.0),
            ),
        ]));

        app.update();
        app.update();

        let insets = app.world().resource::<SafeAreaInsets>();
        assert!(!insets.initialized);
        assert_eq!(insets.generation, 2);
        assert_eq!(
            (
                insets.structural_top,
                insets.structural_right,
                insets.structural_bottom,
                insets.structural_left,
                insets.navigation_top,
                insets.navigation_right,
                insets.navigation_bottom,
                insets.navigation_left,
                insets.gesture_top,
                insets.gesture_right,
                insets.gesture_bottom,
                insets.gesture_left,
            ),
            (0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0)
        );
    }

    #[test]
    fn poll_safe_area_ignores_stale_generation_after_window_recreate() {
        let mut app = safe_area_test_app(TestSafeAreaFeed::new(vec![
            pixels(1, true, 10.0, 20.0, 30.0, 40.0),
            pixels(2, false, 0.0, 0.0, 0.0, 0.0),
            pixels(1, true, 50.0, 60.0, 70.0, 80.0),
        ]));

        app.update();
        app.update();
        app.update();

        let insets = app.world().resource::<SafeAreaInsets>();
        assert_eq!(insets.generation, 2);
        assert!(!insets.initialized);
        assert_eq!(
            (
                insets.structural_top,
                insets.structural_right,
                insets.structural_bottom,
                insets.structural_left,
            ),
            (0.0, 0.0, 0.0, 0.0)
        );
    }

    #[test]
    fn poll_safe_area_degraded_timeout_warns_once_per_generation() {
        let clock = Arc::new(AtomicU64::new(0));
        let mut app = safe_area_test_app(TestSafeAreaFeed::new(vec![pixels(1, false, 0.0, 0.0, 0.0, 0.0)]));
        set_clock(&mut app, clock.clone());

        app.update();
        clock.store(SAFE_AREA_OBSERVATION_TIMEOUT.as_millis() as u64 + 1, Ordering::SeqCst);
        app.update();
        app.update();

        let state = app.world().resource::<SafeAreaObservationState>();
        assert_eq!(state.status, SafeAreaObservationStatus::Degraded);
        assert_eq!(state.degraded_generation, Some(1));
        assert_eq!(state.warned_generation, Some(1));
        assert!(app.world().resource::<SafeAreaInsets>().initialized);
    }

    #[test]
    fn poll_safe_area_new_generation_resets_degraded_state() {
        let clock = Arc::new(AtomicU64::new(0));
        let mut app = safe_area_test_app(TestSafeAreaFeed::new(vec![
            pixels(1, false, 0.0, 0.0, 0.0, 0.0),
            pixels(1, false, 0.0, 0.0, 0.0, 0.0),
            pixels(2, false, 0.0, 0.0, 0.0, 0.0),
        ]));
        set_clock(&mut app, clock.clone());

        app.update();
        clock.store(SAFE_AREA_OBSERVATION_TIMEOUT.as_millis() as u64 + 1, Ordering::SeqCst);
        app.update();
        app.update();

        let state = app.world().resource::<SafeAreaObservationState>();
        assert_eq!(state.status, SafeAreaObservationStatus::Stale);
        assert_eq!(state.degraded_generation, None);
        assert_eq!(state.warned_generation, None);
        assert_eq!(app.world().resource::<SafeAreaInsets>().generation, 2);
        assert!(!app.world().resource::<SafeAreaInsets>().initialized);
    }

    #[test]
    fn poll_safe_area_observed_exits_degraded_state() {
        let clock = Arc::new(AtomicU64::new(0));
        let mut app = safe_area_test_app(TestSafeAreaFeed::new(vec![
            pixels(1, false, 0.0, 0.0, 0.0, 0.0),
            pixels(1, false, 0.0, 0.0, 0.0, 0.0),
            pixels(1, true, 5.0, 6.0, 7.0, 8.0),
        ]));
        set_clock(&mut app, clock.clone());

        app.update();
        clock.store(SAFE_AREA_OBSERVATION_TIMEOUT.as_millis() as u64 + 1, Ordering::SeqCst);
        app.update();
        app.update();

        let state = app.world().resource::<SafeAreaObservationState>();
        assert_eq!(state.status, SafeAreaObservationStatus::Current);
        assert_eq!(state.degraded_generation, None);
        assert_eq!(state.warned_generation, None);
        assert_eq!(
            (
                app.world().resource::<SafeAreaInsets>().structural_top,
                app.world().resource::<SafeAreaInsets>().structural_left
            ),
            (5.0, 8.0)
        );
    }

    #[test]
    fn safe_area_layout_uses_zero_effective_insets_when_uninitialized() {
        let mut app = safe_area_test_app(TestSafeAreaFeed::new(vec![pixels(1, false, 10.0, 20.0, 30.0, 40.0)]));
        let top = app.world_mut().spawn(safe_area_top_spacer(0.0)).id();
        let bottom = app.world_mut().spawn(safe_area_bottom_spacer(0.0)).id();
        let frame = app.world_mut().spawn((SafeAreaFrame, Node::default())).id();

        app.update();

        assert_eq!(app.world().get::<Node>(top).map(|node| node.height), Some(Val::Px(0.0)));
        assert_eq!(
            app.world().get::<Node>(bottom).map(|node| node.height),
            Some(Val::Px(0.0))
        );
        let node = app.world().get::<Node>(frame).expect("frame node");
        assert_eq!(node.padding.left, Val::Px(0.0));
        assert_eq!(node.padding.right, Val::Px(0.0));
    }

    #[test]
    fn safe_area_resources_exist_before_lifecycle_on_enter() {
        #[derive(Resource, Default)]
        struct SeenResources {
            setup_host: bool,
            activated: bool,
        }

        fn assert_resources_on_setup_host(world: &mut World) {
            assert!(world.contains_resource::<SafeAreaInsets>());
            assert!(world.contains_resource::<SafeAreaObservationState>());
            assert!(world.contains_resource::<SafeAreaProvider>());
            world.resource_mut::<SeenResources>().setup_host = true;
        }

        fn assert_resources_on_activated(world: &mut World) {
            assert!(world.contains_resource::<SafeAreaInsets>());
            assert!(world.contains_resource::<SafeAreaObservationState>());
            assert!(world.contains_resource::<SafeAreaProvider>());
            world.resource_mut::<SeenResources>().activated = true;
        }

        let mut app = App::new();
        app.add_plugins((MinimalPlugins, StatesPlugin));
        app.add_plugins(SafeAreaPlugin);
        app.init_resource::<SeenResources>();
        app.init_state::<crate::lifecycle::GuiLifecycleState>();
        app.add_systems(
            OnEnter(crate::lifecycle::GuiLifecycleState::SetupHost),
            assert_resources_on_setup_host,
        );
        app.add_systems(
            OnEnter(crate::lifecycle::GuiLifecycleState::Activated),
            assert_resources_on_activated,
        );

        app.update();
        assert!(app.world().resource::<SeenResources>().setup_host);

        app.world_mut()
            .resource_mut::<NextState<crate::lifecycle::GuiLifecycleState>>()
            .set(crate::lifecycle::GuiLifecycleState::Activated);
        app.update();
        assert!(app.world().resource::<SeenResources>().activated);
    }

    #[test]
    fn safe_area_layout_repairs_nodes_without_resource_change() {
        let mut app = safe_area_test_app(TestSafeAreaFeed::new(vec![pixels(1, true, 12.0, 22.0, 34.0, 11.0)]));
        let top = app.world_mut().spawn(safe_area_top_spacer(0.0)).id();
        let bottom = app.world_mut().spawn(safe_area_bottom_spacer(0.0)).id();
        let frame = app.world_mut().spawn((SafeAreaFrame, Node::default())).id();
        let gate = app
            .world_mut()
            .spawn((SafeAreaObservationGate, Visibility::Hidden))
            .id();

        app.update();

        app.world_mut().get_mut::<Node>(top).expect("top node").height = Val::Px(1.0);
        app.world_mut().get_mut::<Node>(bottom).expect("bottom node").height = Val::Px(2.0);
        {
            let mut node = app.world_mut().get_mut::<Node>(frame).expect("frame node");
            node.padding.left = Val::Px(3.0);
            node.padding.right = Val::Px(4.0);
        }
        *app.world_mut().get_mut::<Visibility>(gate).expect("gate visibility") = Visibility::Hidden;

        app.update();

        assert_eq!(
            app.world().get::<Node>(top).map(|node| node.height),
            Some(Val::Px(12.0))
        );
        assert_eq!(
            app.world().get::<Node>(bottom).map(|node| node.height),
            Some(Val::Px(34.0))
        );
        let node = app.world().get::<Node>(frame).expect("frame node");
        assert_eq!(node.padding.left, Val::Px(11.0));
        assert_eq!(node.padding.right, Val::Px(22.0));
        assert_eq!(app.world().get::<Visibility>(gate), Some(&Visibility::Inherited));
    }

    // T2/default JUSTIFY: this contract spans the PreUpdate provider poll,
    // resource observation, and Update layout repair. An App fixture is the
    // smallest level that proves schedule ordering and next-frame repair;
    // MinimalPlugins, an in-memory feed/clock, and synthetic UI components
    // keep it free of external I/O, real time, Android/JNI, user data, global
    // resources, and shared ports. This test has no Window and uses the
    // scale=1 fallback; adjacent Safe Area tests cover the synthetic Window path.
    #[test]
    fn safe_area_equivalent_write_guard_preserves_layout_ticks() {
        let mut app = safe_area_test_app(TestSafeAreaFeed::new(vec![
            pixels(1, true, 12.0, 22.0, 34.0, 11.0),
            pixels(1, true, 12.0, 22.0, 34.0, 11.0),
        ]));
        set_clock(&mut app, Arc::new(AtomicU64::new(0)));
        let top = app.world_mut().spawn(safe_area_top_spacer(0.0)).id();
        let bottom = app.world_mut().spawn(safe_area_bottom_spacer(0.0)).id();
        let frame = app.world_mut().spawn((SafeAreaFrame, Node::default())).id();
        let gate = app
            .world_mut()
            .spawn((SafeAreaObservationGate, Visibility::Hidden))
            .id();

        app.update();
        app.world_mut().clear_trackers();
        app.world_mut().run_schedule(Main);

        assert!(
            !app.world()
                .entity(top)
                .get_ref::<Node>()
                .expect("top node")
                .is_changed()
        );
        assert!(
            !app.world()
                .entity(bottom)
                .get_ref::<Node>()
                .expect("bottom node")
                .is_changed()
        );
        assert!(
            !app.world()
                .entity(frame)
                .get_ref::<Node>()
                .expect("frame node")
                .is_changed()
        );
        assert!(
            !app.world()
                .entity(gate)
                .get_ref::<Visibility>()
                .expect("gate visibility")
                .is_changed()
        );

        app.world_mut().get_mut::<Node>(top).expect("top node").height = Val::Px(1.0);
        app.world_mut().get_mut::<Node>(bottom).expect("bottom node").height = Val::Px(2.0);
        {
            let mut node = app.world_mut().get_mut::<Node>(frame).expect("frame node");
            node.padding.left = Val::Px(3.0);
            node.padding.right = Val::Px(4.0);
        }
        *app.world_mut().get_mut::<Visibility>(gate).expect("gate visibility") = Visibility::Hidden;
        app.world_mut().run_schedule(Main);

        assert_eq!(
            app.world().get::<Node>(top).map(|node| node.height),
            Some(Val::Px(12.0))
        );
        assert_eq!(
            app.world().get::<Node>(bottom).map(|node| node.height),
            Some(Val::Px(34.0))
        );
        let node = app.world().get::<Node>(frame).expect("frame node");
        assert_eq!(node.padding.left, Val::Px(11.0));
        assert_eq!(node.padding.right, Val::Px(22.0));
        assert_eq!(app.world().get::<Visibility>(gate), Some(&Visibility::Inherited));

        let new_top = app.world_mut().spawn(safe_area_top_spacer(0.0)).id();
        let new_bottom = app.world_mut().spawn(safe_area_bottom_spacer(0.0)).id();
        let new_frame = app.world_mut().spawn((SafeAreaFrame, Node::default())).id();
        let new_gate = app
            .world_mut()
            .spawn((SafeAreaObservationGate, Visibility::Hidden))
            .id();
        app.world_mut().clear_trackers();
        app.world_mut().run_schedule(Main);

        assert_eq!(
            app.world().get::<Node>(new_top).map(|node| node.height),
            Some(Val::Px(12.0))
        );
        assert_eq!(
            app.world().get::<Node>(new_bottom).map(|node| node.height),
            Some(Val::Px(34.0))
        );
        let node = app.world().get::<Node>(new_frame).expect("new frame node");
        assert_eq!(node.padding.left, Val::Px(11.0));
        assert_eq!(node.padding.right, Val::Px(22.0));
        assert_eq!(app.world().get::<Visibility>(new_gate), Some(&Visibility::Inherited));
    }

    #[test]
    fn safe_area_equivalent_write_guard_preserves_observation_tick() {
        let mut app = safe_area_test_app(TestSafeAreaFeed::new(vec![
            pixels(1, true, 12.0, 22.0, 34.0, 11.0),
            pixels(1, true, 12.0, 22.0, 34.0, 11.0),
            pixels(2, true, 5.0, 6.0, 7.0, 8.0),
            pixels(3, false, 0.0, 0.0, 0.0, 0.0),
            pixels(3, true, 9.0, 10.0, 11.0, 12.0),
        ]));
        set_clock(&mut app, Arc::new(AtomicU64::new(0)));

        app.update();
        app.world_mut().clear_trackers();
        app.world_mut().run_schedule(Main);

        assert!(!app.world().resource_ref::<SafeAreaObservationState>().is_changed());

        app.update();
        let state = app.world().resource::<SafeAreaObservationState>();
        assert_eq!(state.status, SafeAreaObservationStatus::Current);
        assert_eq!(state.generation, 2);
        assert_eq!(state.pending_since_seconds, None);
        assert_eq!(state.warned_generation, None);
        assert_eq!(state.degraded_generation, None);

        app.world_mut().clear_trackers();
        app.world_mut().run_schedule(Main);
        let state = app.world().resource_ref::<SafeAreaObservationState>();
        assert!(state.is_changed());
        assert_eq!(state.status, SafeAreaObservationStatus::Stale);
        assert_eq!(state.generation, 3);
        assert!(state.pending_since_seconds.is_some());

        app.world_mut().clear_trackers();
        app.world_mut().run_schedule(Main);
        let state = app.world().resource_ref::<SafeAreaObservationState>();
        assert!(state.is_changed());
        assert_eq!(state.status, SafeAreaObservationStatus::Current);
        assert_eq!(state.generation, 3);
        assert_eq!(state.pending_since_seconds, None);
        assert_eq!(state.warned_generation, None);
        assert_eq!(state.degraded_generation, None);
        let insets = app.world().resource::<SafeAreaInsets>();
        assert!(insets.initialized);
        assert_eq!((insets.structural_top, insets.structural_left), (9.0, 12.0));
    }

    #[test]
    fn poll_safe_area_scales_four_sides_by_primary_window_scale_factor() {
        let mut app = safe_area_test_app(TestSafeAreaFeed::new(vec![pixels(1, true, 10.0, 20.0, 30.0, 40.0)]));
        spawn_window(&mut app, 2.0);

        app.update();

        let insets = app.world().resource::<SafeAreaInsets>();
        assert_eq!(
            (
                insets.structural_top,
                insets.structural_right,
                insets.structural_bottom,
                insets.structural_left,
            ),
            (5.0, 10.0, 15.0, 20.0)
        );
    }

    #[test]
    fn poll_safe_area_scales_all_source_fields() {
        let mut app = safe_area_test_app(TestSafeAreaFeed::new(vec![all_source_pixels(
            1,
            true,
            (10.0, 20.0, 30.0, 40.0),
            (2.0, 4.0, 48.0, 6.0),
            (8.0, 10.0, 12.0, 14.0),
        )]));
        spawn_window(&mut app, 2.0);

        app.update();

        let insets = app.world().resource::<SafeAreaInsets>();
        assert_eq!(
            (
                insets.structural_top,
                insets.structural_right,
                insets.structural_bottom,
                insets.structural_left,
            ),
            (5.0, 10.0, 15.0, 20.0)
        );
        assert_eq!(
            (
                insets.navigation_top,
                insets.navigation_right,
                insets.navigation_bottom,
                insets.navigation_left,
            ),
            (1.0, 2.0, 24.0, 3.0)
        );
        assert_eq!(
            (
                insets.gesture_top,
                insets.gesture_right,
                insets.gesture_bottom,
                insets.gesture_left,
            ),
            (4.0, 5.0, 6.0, 7.0)
        );
    }

    #[test]
    fn safe_area_updates_when_only_navigation_or_gesture_source_changes() {
        let mut app = safe_area_test_app(TestSafeAreaFeed::new(vec![
            all_source_pixels(
                1,
                true,
                (10.0, 20.0, 30.0, 40.0),
                (0.0, 0.0, 1.0, 0.0),
                (0.0, 0.0, 2.0, 0.0),
            ),
            all_source_pixels(
                1,
                true,
                (10.0, 20.0, 30.0, 40.0),
                (0.0, 0.0, 50.0, 0.0),
                (0.0, 0.0, 60.0, 0.0),
            ),
        ]));

        app.update();
        app.update();

        let insets = app.world().resource::<SafeAreaInsets>();
        assert_eq!(insets.generation, 1);
        assert_eq!(insets.navigation_bottom, 50.0);
        assert_eq!(insets.gesture_bottom, 60.0);
        assert_eq!(
            (
                insets.structural_top,
                insets.structural_right,
                insets.structural_bottom,
                insets.structural_left,
            ),
            (10.0, 20.0, 30.0, 40.0)
        );
    }

    #[test]
    fn safe_area_plugin_preserves_preinserted_provider() {
        let feed = TestSafeAreaFeed::new(vec![pixels(9, true, 1.0, 2.0, 3.0, 4.0)]);
        let mut app = App::new();
        app.add_plugins(MinimalPlugins);
        app.insert_resource(feed.provider());
        app.add_plugins(SafeAreaPlugin);

        app.update();

        assert_eq!(app.world().resource::<SafeAreaInsets>().generation, 9);
    }

    #[test]
    fn safe_area_poll_uses_standard_time_update_strategy_in_tests() {
        let mut app = safe_area_test_app(TestSafeAreaFeed::new(vec![pixels(1, true, 0.0, 0.0, 0.0, 0.0)]));
        app.insert_resource(TimeUpdateStrategy::ManualDuration(Duration::from_millis(16)));

        app.update();

        assert!(app.world().resource::<SafeAreaInsets>().initialized);
    }
}
