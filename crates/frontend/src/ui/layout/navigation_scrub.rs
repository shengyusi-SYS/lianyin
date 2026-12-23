//! The navigation capsule maps the pointer to the visible pair of routed pages.

use bevy::{
    input_focus::{FocusCause, InputFocus, InputFocusVisible},
    picking::{
        events::{PointerCancel, PointerDrag, PointerDragEnd, PointerDragStart, PointerPress},
        pointer::{PointerAction, PointerButton, PointerId, PointerInput},
    },
    prelude::*,
    window::{PrimaryWindow, RequestRedraw},
};
use bevy_ui_router::prelude::{
    NavigationRequestId, RequestLookup, RequestStatus, RouterHandle, RouterNavigation, RouterSnapshots,
};
use std::time::Duration;

use super::{
    NAV_SECTIONS, NavItem,
    navigation_motion::{self, NavCapsulePose, ShellMotion},
};
use crate::router_setup::{PageArgs, PageNavigationState, page_location, prepare_preview_pages};

const DRAG_THRESHOLD: f32 = 8.0;
const LAST_SLOT: f32 = (NAV_SECTIONS.len() - 1) as f32;

#[derive(Resource, Default)]
pub(super) struct ShellScrub(Option<Scrub>, Option<SavedPointerFocus>);

struct SavedPointerFocus {
    pointer: PointerId,
    button: Entity,
    focused: Option<Entity>,
    visible: bool,
}

struct Scrub {
    router: RouterHandle,
    pointer: PointerId,
    origin: u8,
    origin_has_toolbar: bool,
    origin_page: Entity,
    capsule: Entity,
    centers: [f32; NAV_SECTIONS.len()],
    requested: f32,
    rendered: f32,
    crossed_threshold: bool,
    pages: [Option<Preview>; NAV_SECTIONS.len()],
    source_mounts: Vec<Entity>,
    presenting: Option<[u8; 2]>,
    shown: Option<[u8; 2]>,
    release: Option<Release>,
    submitted: Option<NavigationRequestId>,
    saved_focus: Option<SavedPointerFocus>,
}

struct Preview {
    request: NavigationRequestId,
    surfaces: Option<Vec<Entity>>,
}

impl Preview {
    fn new(request: NavigationRequestId) -> Self {
        Self {
            request,
            surfaces: None,
        }
    }
}

struct Release {
    target: u8,
    start: Option<Settle>,
}

struct Settle {
    started: Duration,
    page_from: f32,
    capsule_from: f32,
}

impl ShellScrub {
    pub(super) fn is_tracking(&self) -> bool {
        self.0.is_some()
    }
    pub(super) fn is_moving(&self) -> bool {
        self.0.as_ref().is_some_and(|drag| drag.crossed_threshold)
    }

    pub(super) fn toolbar_offset(&self, slot: u8) -> Option<f32> {
        self.0.as_ref().filter(|drag| drag.crossed_threshold).map(|drag| {
            if slot == drag.origin && !drag.origin_has_toolbar {
                1.
            } else {
                drag.page_offset(slot)
            }
        })
    }

    pub(super) fn submitted(&self, request: NavigationRequestId) -> bool {
        self.0.as_ref().is_some_and(|drag| drag.submitted == Some(request))
    }
}

pub(super) fn start(
    event: On<PointerDragStart>,
    nodes: Query<(&NavItem, &UiGlobalTransform)>,
    window: Query<&Window, With<PrimaryWindow>>,
    navigation: Res<PageNavigationState>,
    motion: Res<ShellMotion>,
    capsules: Query<Entity, With<NavCapsulePose>>,
    mut scene: ResMut<ShellScrub>,
) {
    let Ok((item, _)) = nodes.get(event.entity) else {
        return;
    };
    let Some(page) = navigation.current() else { return };
    let Some(current) = navigation_motion::nav_slot(&page.route_id) else {
        return;
    };
    let Some(origin_page) = page.instance() else { return };
    let Ok(capsule) = capsules.single() else { return };
    let Some(router) = navigation.router_handle() else {
        return;
    };
    if scene.0.is_some()
        || motion.is_active()
        || navigation.has_pending()
        || event.button != PointerButton::Primary
        || current != item.slot
    {
        return;
    }
    let scale = window.single().map_or(1.0, Window::scale_factor);
    let mut centers = [0.0; NAV_SECTIONS.len()];
    for (item, transform) in &nodes {
        centers[usize::from(item.slot)] = transform.translation.x / scale;
    }
    if !centers.windows(2).all(|pair| pair[0] < pair[1]) {
        return;
    }
    let saved_focus = scene
        .1
        .take()
        .filter(|focus| focus.pointer == event.pointer.id && focus.button == event.entity);
    scene.0 = Some(Scrub {
        router,
        pointer: event.pointer.id,
        origin: current,
        origin_has_toolbar: navigation_motion::toolbar_slot(&page.route_id).is_some(),
        origin_page,
        capsule,
        centers,
        requested: f32::from(current),
        rendered: f32::from(current),
        crossed_threshold: false,
        pages: std::array::from_fn(|_| None),
        source_mounts: Vec::new(),
        presenting: None,
        shown: None,
        release: None,
        submitted: None,
        saved_focus,
    });
}

pub(super) fn remember_pointer_focus(
    event: On<PointerPress>,
    nodes: Query<&NavItem>,
    navigation: Res<PageNavigationState>,
    focus: Res<InputFocus>,
    visible: Res<InputFocusVisible>,
    mut scene: ResMut<ShellScrub>,
) {
    let current = navigation
        .current()
        .and_then(|page| navigation_motion::nav_slot(&page.route_id));
    if event.button == PointerButton::Primary && nodes.get(event.entity).is_ok_and(|item| Some(item.slot) == current) {
        scene.1 = Some(SavedPointerFocus {
            pointer: event.pointer.id,
            button: event.entity,
            focused: focus.get(),
            visible: visible.0,
        });
    }
}

pub(super) fn drag(event: On<PointerDrag>, mut scene: ResMut<ShellScrub>) {
    let Some(drag) = scene
        .0
        .as_mut()
        .filter(|drag| drag.pointer == event.pointer.id && drag.release.is_none())
    else {
        return;
    };
    if event.button == PointerButton::Primary && (drag.crossed_threshold || event.distance.x.abs() >= DRAG_THRESHOLD) {
        drag.crossed_threshold = true;
        let x = drag.centers[usize::from(drag.origin)] + event.distance.x;
        let index = drag
            .centers
            .partition_point(|center| *center <= x)
            .saturating_sub(1)
            .min(NAV_SECTIONS.len() - 2);
        let interval = drag.centers[index + 1] - drag.centers[index];
        drag.requested = index as f32 + ((x - drag.centers[index]) / interval).clamp(0.0, 1.0);
    }
}

pub(super) fn end(event: On<PointerDragEnd>, mut scene: ResMut<ShellScrub>) {
    if event.button != PointerButton::Primary {
        return;
    }
    let Some(drag) = scene
        .0
        .as_mut()
        .filter(|drag| drag.pointer == event.pointer.id && drag.release.is_none())
    else {
        return;
    };
    if !drag.crossed_threshold {
        scene.0 = None;
    } else {
        drag.release = Some(Release {
            target: drag.requested.round() as u8,
            start: None,
        });
    }
}

pub(super) fn cancel(event: On<PointerCancel>, mut scene: ResMut<ShellScrub>) {
    cancel_gesture(event.pointer.id, &mut scene);
}

pub(super) fn cancel_unhovered_pointer(mut inputs: MessageReader<PointerInput>, mut scene: ResMut<ShellScrub>) {
    // Picking reports PointerCancel to the hovered entity. The gesture belongs
    // to the original button even when the pointer has moved away from it.
    let Some(active) = scene.0.as_ref().filter(|gesture| gesture.submitted.is_none()) else {
        inputs.clear();
        return;
    };
    let pointer = active.pointer;
    if inputs
        .read()
        .any(|input| input.pointer_id == pointer && matches!(input.action, PointerAction::Cancel))
    {
        cancel_gesture(pointer, &mut scene);
    }
}

pub(crate) fn cancel_navigation_preview(world: &mut World) -> bool {
    let Some(mut scene) = world.get_resource_mut::<ShellScrub>() else {
        return false;
    };
    let Some(pointer) = scene
        .0
        .as_ref()
        .filter(|d| d.crossed_threshold && d.submitted.is_none())
        .map(|d| d.pointer)
    else {
        return false;
    };
    cancel_gesture(pointer, &mut scene);
    true
}

fn cancel_gesture(pointer: PointerId, scene: &mut ShellScrub) {
    let Some(drag) = scene
        .0
        .as_mut()
        .filter(|drag| drag.pointer == pointer && drag.submitted.is_none())
    else {
        return;
    };
    if drag.crossed_threshold {
        drag.release = Some(Release {
            target: drag.origin,
            start: None,
        });
    } else {
        scene.0 = None;
    }
}

fn adjacent(slot: f32) -> [u8; 2] {
    let lower = slot.floor().min(LAST_SLOT - 1.0) as u8;
    [lower, lower + 1]
}

pub(super) fn apply(world: &mut World) {
    world.resource_scope(|world, mut model: bevy::ecs::change_detection::Mut<ShellScrub>| {
        if model.0.as_mut().is_some_and(|scrub| !scrub.apply(world)) {
            model.0.take().unwrap().restore(world);
        }
    });
}

impl Scrub {
    fn apply(&mut self, world: &mut World) -> bool {
        let navigation = world.resource::<PageNavigationState>();
        let active_page = navigation.current().and_then(|page| page.instance());
        if active_page != Some(self.origin_page)
            || (self.submitted.is_none() && navigation.has_pending())
            || self.submitted.is_some_and(|request| self.finished(world, request))
        {
            return false;
        }
        if !self.crossed_threshold {
            return true;
        }
        if let Some(saved) = self.saved_focus.take()
            && world.resource::<InputFocus>().get() == Some(saved.button)
        {
            if let Some(entity) = saved.focused.filter(|entity| world.get_entity(*entity).is_ok()) {
                world.resource_mut::<InputFocus>().set(entity, FocusCause::Navigated);
            } else {
                world.resource_mut::<InputFocus>().clear();
            }
            world.resource_mut::<InputFocusVisible>().0 = saved.visible;
        }
        if self.submitted.is_some() {
            return true;
        }
        let back_to_origin = self
            .release
            .as_ref()
            .is_some_and(|release| release.target == self.origin);
        let page_position = if navigation_motion::reduce_motion() {
            self.requested.round()
        } else {
            self.requested
        };
        let requested_pair = adjacent(page_position);
        if self.presenting.is_none()
            && self.shown == Some(requested_pair)
            && self.release.is_none()
            && self.rendered == page_position
            && world
                .get::<NavCapsulePose>(self.capsule)
                .is_some_and(|pose| pose.slot == self.requested)
        {
            return true;
        }
        if let Some(pair) = self.presenting {
            if self.requests(pair).any(|request| self.finished(world, request)) {
                return false;
            }
            let router = world.resource::<RouterNavigation>();
            if !self
                .requests(pair)
                .all(|request| router.preview_is_visible(self.router, request))
            {
                if self.release.is_none() {
                    self.apply_capsule_pose(world, self.requested);
                }
                world.write_message(RequestRedraw);
                return true;
            }
            self.presenting = None;
            self.replace_visible_pair(world, pair);
        }
        let pair = if back_to_origin {
            let Some(pair) = self.shown else { return false };
            pair
        } else {
            requested_pair
        };
        let switching = self.shown != Some(pair);
        if switching {
            match self.prepare_pair(world, pair) {
                Some(true) => self.present_pair(world, pair),
                Some(false) => {}
                None => return false,
            }
        }

        let mut done = false;
        let source_position = self.source_position();
        let mut capsule = self.requested;
        if let Some(release) = self.release.as_mut() {
            capsule = world
                .get::<NavCapsulePose>(self.capsule)
                .map_or(capsule, |pose| pose.slot);
            if !switching {
                let now = world.resource::<Time<Real>>().elapsed();
                let settle = release.start.get_or_insert_with(|| Settle {
                    started: now,
                    page_from: self.rendered.clamp(f32::from(pair[0]), f32::from(pair[1])),
                    capsule_from: capsule,
                });
                let progress = release_progress(now.saturating_sub(settle.started));
                let target = if back_to_origin {
                    source_position
                } else {
                    f32::from(release.target)
                };
                self.rendered = settle.page_from.lerp(target, progress);
                capsule = settle.capsule_from.lerp(f32::from(release.target), progress);
                done = progress >= 1.0;
            }
        } else if let Some([left, right]) = self.shown {
            // Keep the viewport covered by the last laid-out pair while the
            // next page is staging. The capsule stays directly under the pointer.
            self.rendered = page_position.clamp(f32::from(left), f32::from(right));
        }

        if self.apply_pose(world, capsule) || switching || self.release.is_some() {
            world.write_message(RequestRedraw);
        }

        if !done {
            return true;
        }
        let target = self.release.as_ref().unwrap().target;
        if target == self.origin {
            return false;
        }
        let Some(page) = &self.pages[usize::from(target)] else {
            return false;
        };
        let request = page.request;
        if world
            .resource_mut::<RouterNavigation>()
            .commit_preview(self.router, request)
        {
            self.submitted = Some(request);
            return true;
        }
        false
    }

    fn prepare_pair(&mut self, world: &mut World, pair: [u8; 2]) -> Option<bool> {
        let mut ready = true;
        for slot in pair {
            if slot == self.origin {
                continue;
            }
            let index = usize::from(slot);
            if self.pages[index].is_none() {
                let destination = page_location(NAV_SECTIONS[index], PageArgs::new());
                let request = world
                    .resource_mut::<RouterNavigation>()
                    .preview(self.router, destination)
                    .ok()?;
                self.pages[index] = Some(Preview::new(request));
            }
            let page = self.pages[index].as_ref().unwrap();
            let request = page.request;
            if page.surfaces.is_some() {
                continue;
            }
            if self.finished(world, request) {
                return None;
            }
            let Some(context) = world
                .resource::<RouterNavigation>()
                .preview_context(self.router, request)
                .cloned()
            else {
                ready = false;
                continue;
            };
            prepare_preview_pages(world, &context);
            // A tap can interrupt settling and snapshot the active route's surface.
            // Move its inner mount so the router never saves a drag offset as the resting pose.
            if self.source_mounts.is_empty() {
                self.source_mounts = context
                    .leaving()
                    .iter()
                    .filter(|target| target.is_outermost())
                    .map(|target| target.content())
                    .collect();
            }
            self.pages[index].as_mut().unwrap().surfaces = Some(
                context
                    .entering()
                    .iter()
                    .filter(|target| target.is_outermost())
                    .map(|target| target.surface())
                    .collect(),
            );
        }
        Some(ready)
    }

    fn requests(&self, pair: [u8; 2]) -> impl Iterator<Item = NavigationRequestId> + '_ {
        pair.into_iter()
            .filter_map(|slot| self.pages[usize::from(slot)].as_ref().map(|page| page.request))
    }

    fn finished(&self, world: &World, request: NavigationRequestId) -> bool {
        matches!(world.resource::<RouterSnapshots>().request(self.router, request),
            RequestLookup::Found(value) if matches!(value.status(), RequestStatus::Succeeded | RequestStatus::Failed(_)))
    }

    fn present_pair(&mut self, world: &mut World, pair: [u8; 2]) {
        let mut router = world.resource_mut::<RouterNavigation>();
        for request in self.requests(pair) {
            router.set_preview_visible(self.router, request, true);
        }
        self.presenting = Some(pair);
    }

    fn replace_visible_pair(&mut self, world: &mut World, pair: [u8; 2]) {
        let Some(previous) = self.shown.replace(pair) else {
            return;
        };
        for slot in previous.into_iter().filter(|slot| !pair.contains(slot)) {
            let Some(page) = &self.pages[usize::from(slot)] else {
                continue;
            };
            let outside = if slot < pair[0] { -100.0 } else { 100.0 };
            for &surface in page.surfaces.iter().flatten() {
                navigation_motion::set_page_translation(world, surface, outside);
            }
            // Keep the old page until the new pair is visible. Clip it out of
            // this frame while the router restores and hides it next update.
            world
                .resource_mut::<RouterNavigation>()
                .set_preview_visible(self.router, page.request, false);
        }
        world.write_message(RequestRedraw);
    }

    /// While another pair is staging the capsule may already be ahead of
    /// the rendered pages. Chrome must follow the pages that are on screen.
    fn page_offset(&self, slot: u8) -> f32 {
        if slot == self.origin {
            (self.source_position() - self.rendered).clamp(-1., 1.)
        } else if self.shown.is_some_and(|pair| pair.contains(&slot)) {
            f32::from(slot) - self.rendered
        } else {
            1.
        }
    }

    fn apply_pose(&self, world: &mut World, capsule: f32) -> bool {
        let mut changed = false;
        let source_x = 100. * self.page_offset(self.origin);
        for &mount in &self.source_mounts {
            changed |= navigation_motion::set_page_translation(world, mount, source_x);
        }
        for slot in self.shown.into_iter().flatten() {
            if let Some(surfaces) = self.pages[usize::from(slot)]
                .as_ref()
                .and_then(|page| page.surfaces.as_ref())
            {
                let x = 100. * self.page_offset(slot);
                for &surface in surfaces {
                    changed |= navigation_motion::set_page_translation(world, surface, x);
                }
            }
        }
        changed | self.apply_capsule_pose(world, capsule)
    }

    fn apply_capsule_pose(&self, world: &mut World, capsule: f32) -> bool {
        if let Some(mut pose) = world.get_mut::<NavCapsulePose>(self.capsule)
            && pose.slot != capsule
        {
            pose.slot = capsule;
            return true;
        }
        false
    }

    fn source_position(&self) -> f32 {
        if self
            .release
            .as_ref()
            .is_some_and(|release| release.target == self.origin)
            && let Some([left, right]) = self.shown
        {
            if self.origin < left {
                return f32::from(left) - 1.0;
            }
            if self.origin > right {
                return f32::from(right) + 1.0;
            }
        }
        f32::from(self.origin)
    }

    fn restore(self, world: &mut World) {
        for &mount in &self.source_mounts {
            navigation_motion::set_page_translation(world, mount, 0.0);
        }
        let mut router = world.resource_mut::<RouterNavigation>();
        for page in self.pages.into_iter().flatten() {
            router.cancel_preview(self.router, page.request);
        }
        world.write_message(RequestRedraw);
    }
}

fn release_progress(elapsed: Duration) -> f32 {
    if navigation_motion::reduce_motion() {
        1.0
    } else {
        navigation_motion::settle_progress(elapsed)
    }
}
