//! Own the real routed page pair only while dragging. Taps use the ordinary
//! transition driver. The gesture and optical animation outlive that transition.

use bevy::{prelude::*, window::RequestRedraw};
use bevy_ui_router::prelude::{
    NavigationRequestId, RequestLookup, RequestStatus, RouterHandle, RouterNavigation, RouterSnapshots,
};
use std::time::Duration;

use super::{
    NAV_SECTIONS,
    input::Press,
    lens::{Aim, Lens},
    motion::{self, ShellMotion},
};
use crate::router_setup::{PageArgs, PageNavigationState, page_location, prepare_preview_pages, with_page_navigation};

#[derive(Resource, Default)]
pub(super) struct Gesture {
    pub(super) press: Option<Press>,
    preview: Option<PagePreview>,
}

struct PagePreview {
    router: RouterHandle,
    origin: u8,
    origin_has_toolbar: bool,
    origin_page: Entity,
    pages: [Option<Candidate>; NAV_SECTIONS.len()],
    source_mounts: Vec<Entity>,
    shown: Positions,
    release: Option<Release>,
    submitted: Option<NavigationRequestId>,
    replace: bool,
}

struct Candidate {
    request: NavigationRequestId,
    surfaces: Option<Vec<Entity>>,
    visible: bool,
}

impl Candidate {
    fn new(request: NavigationRequestId) -> Self {
        Self {
            request,
            surfaces: None,
            visible: false,
        }
    }
}

/// Horizontal positions in viewport widths, indexed by tab. During a drag,
/// a whole page needs one mount, a partial page needs its neighbour. A fast
/// release can bring in a distant target without staging intervening routes.
#[derive(Clone, Copy, PartialEq)]
struct Positions([Option<f32>; NAV_SECTIONS.len()]);

impl Positions {
    fn at(position: f32) -> Self {
        let mut offsets = [None; NAV_SECTIONS.len()];
        for slot in [position.floor(), position.ceil()] {
            offsets[slot as usize] = Some(slot - position);
        }
        Self(offsets)
    }

    fn offset(&self, slot: u8) -> f32 {
        let i = usize::from(slot);
        self.0[i].unwrap_or_else(|| {
            if self.0[..i].iter().any(Option::is_some) {
                1.
            } else {
                -1.
            }
        })
    }

    fn landing(mut self, target: u8) -> Release {
        let i = usize::from(target);
        if self.0[i].is_none() {
            // Enter just beyond the last painted edge, including on reversal.
            let edge = if let Some(last) = self.0[..i].iter().flatten().next_back() {
                last + 1.
            } else {
                self.0[i + 1..].iter().flatten().next().copied().unwrap_or_default() - 1.
            };
            self.0[i] = Some(edge);
        }
        Release {
            target,
            from: self,
            started: None,
        }
    }
}

struct Release {
    target: u8,
    from: Positions,
    started: Option<Duration>,
}

impl Release {
    fn sample(&mut self, now: Duration, reduced: bool) -> (Positions, bool) {
        let distance = self.from.offset(self.target);
        let start = *self.started.get_or_insert(now);
        let progress = if reduced || distance == 0. {
            1.
        } else {
            motion::settle_progress(now.saturating_sub(start))
        };
        let shift = distance * progress;
        (Positions(self.from.0.map(|x| x.map(|x| x - shift))), progress >= 1.)
    }
}

impl Gesture {
    pub(super) fn begin(&mut self, press: Press, commands: &mut Commands) {
        // A new press can arrive during the previous settle. A submitted
        // request still belongs to the router until publication.
        if self.submitted().is_none()
            && let Some(previous) = self.preview.take()
        {
            commands.queue(move |world: &mut World| previous.restore(world));
        }
        self.press = Some(press);
    }

    pub(super) fn aim(&self) -> Option<Aim> {
        self.press.as_ref().map(|press| press.aim)
    }

    pub(super) fn is_moving(&self) -> bool {
        self.preview.is_some()
    }

    pub(super) fn toolbar_offset(&self, slot: u8) -> Option<f32> {
        self.preview.as_ref().map(|drag| {
            if slot == drag.origin && !drag.origin_has_toolbar {
                1.
            } else {
                drag.shown.offset(slot)
            }
        })
    }

    pub(super) fn submitted(&self) -> Option<NavigationRequestId> {
        self.preview.as_ref()?.submitted
    }
}

/// No exclusive world access while a stationary finger rests on the rail.
pub(super) fn needs_update(scrub: Res<Gesture>, lens: Res<Lens>, navigation: Res<PageNavigationState>) -> bool {
    let Some(press) = scrub.press.as_ref() else {
        return scrub.preview.is_some();
    };
    if !press.aim.held || navigation.is_changed() {
        return true;
    }
    if !press.aim.follow {
        return scrub.preview.is_some();
    }
    scrub.preview.as_ref().is_none_or(|drag| {
        drag.release.is_some()
            || drag.shown != Positions::at(press.position(&lens))
            || drag
                .pages
                .iter()
                .zip(drag.shown.0)
                .any(|(page, x)| x.is_none() && page.as_ref().is_some_and(|p| p.visible))
    })
}

pub(super) fn apply(world: &mut World) {
    world.resource_scope(|world, mut model: bevy::ecs::change_detection::Mut<Gesture>| {
        let scene = &mut *model;
        let Some(press) = &mut scene.press else {
            scene.clear_preview(world);
            return;
        };
        if let Some(drag) = &scene.preview
            && drag.submitted.is_some()
        {
            if !drag.submitted_pending(world) {
                if !press.aim.held {
                    scene.press = None;
                }
                scene.clear_preview(world);
            }
            return;
        }
        let navigation = world.resource::<PageNavigationState>();
        let current = navigation.current();
        let owns_press = press
            .opened
            .is_some_and(|request| navigation.is_latest_request(request));
        if owns_press && navigation.has_pending() {
            return;
        }
        if press.opened.is_some() && !owns_press
            || navigation.has_pending()
            || current.and_then(|page| motion::nav_slot(&page.route_id)) != Some(press.anchor)
        {
            scene.press = None;
            scene.clear_preview(world);
            return;
        }
        if press.cancelled && owns_press {
            with_page_navigation(world, |nav| nav.back());
            scene.press = None;
            scene.clear_preview(world);
            return;
        }
        if !press.aim.follow {
            if !press.aim.held {
                scene.press = None;
            }
            scene.clear_preview(world);
            return;
        }
        // A preview needs the published source at rest. Finish any old tap
        // before the router snapshots surfaces for the drag.
        if world.resource::<ShellMotion>().is_active() {
            return;
        }
        let Some(origin_page) = current.and_then(|page| page.instance()) else {
            return;
        };
        let Some(router) = navigation.router_handle() else {
            return;
        };
        let origin_has_toolbar = current.is_some_and(|page| motion::toolbar_slot(&page.route_id).is_some());
        let position = press.position(world.resource::<Lens>());
        let drag = scene.preview.get_or_insert_with(|| PagePreview {
            router,
            origin: press.anchor,
            origin_has_toolbar,
            origin_page,
            replace: owns_press,
            shown: Positions::at(f32::from(press.anchor)),
            pages: std::array::from_fn(|_| None),
            source_mounts: Vec::new(),
            release: None,
            submitted: None,
        });
        if !press.aim.held && drag.release.is_none() {
            drag.release = Some(drag.shown.landing(press.aim.slot as u8));
        }
        if drag.origin_page != origin_page || !drag.apply(world, position, press.reduced) {
            scene.press = None;
            scene.clear_preview(world);
        }
    });
}

impl Gesture {
    fn clear_preview(&mut self, world: &mut World) {
        if let Some(drag) = self.preview.take() {
            drag.restore(world);
        }
    }
}

impl PagePreview {
    fn submitted_pending(&self, world: &World) -> bool {
        self.submitted.is_some_and(|request| !self.finished(world, request))
            && world
                .resource::<PageNavigationState>()
                .current()
                .and_then(|page| page.instance())
                == Some(self.origin_page)
    }

    fn apply(&mut self, world: &mut World, page_position: f32, reduced: bool) -> bool {
        let wanted = self
            .release
            .as_ref()
            .map_or_else(|| Positions::at(page_position), |release| release.from);
        let Some(ready) = self.prepare(world, wanted) else {
            return false;
        };
        // Keep the last laid-out pages in place until every incoming surface
        // can be painted. Start the settle clock only once that is true.
        let mut landed = None;
        if ready {
            if let Some(release) = &mut self.release {
                let (positions, done) = release.sample(world.resource::<Time<Real>>().elapsed(), reduced);
                self.shown = positions;
                landed = done.then_some(release.target);
            } else {
                self.shown = wanted;
            }
        }
        self.paint(world, wanted);
        world.write_message(RequestRedraw);
        let Some(target) = landed else { return true };
        if target == self.origin {
            return false;
        }
        let Some(page) = &self.pages[usize::from(target)] else {
            return false;
        };
        let request = page.request;
        if self.replace {
            // The press already pushed one history entry. A retarget consumes
            // that entry, or pops it when we landed back at its exact source.
            let destination = page_location(NAV_SECTIONS[usize::from(target)], PageArgs::new());
            self.submitted = with_page_navigation(world, |nav| {
                if nav.previous_location() == Some(&destination) {
                    nav.back_request()
                } else {
                    nav.replace(destination)
                        .map_err(|error| warn!(%error, "cannot retarget tab"))
                        .ok()
                }
            })
            .flatten();
        } else if world
            .resource_mut::<RouterNavigation>()
            .commit_preview(self.router, request)
        {
            self.submitted = Some(request);
        }
        self.submitted.is_some()
    }

    fn prepare(&mut self, world: &mut World, wanted: Positions) -> Option<bool> {
        let mut ready = true;
        for (index, offset) in wanted.0.into_iter().enumerate() {
            if offset.is_none() || index == usize::from(self.origin) {
                continue;
            }
            if self.pages[index].is_none() {
                let destination = page_location(NAV_SECTIONS[index], PageArgs::new());
                let request = world
                    .resource_mut::<RouterNavigation>()
                    .preview(self.router, destination)
                    .map_err(|error| warn!(?error, route = NAV_SECTIONS[index], "cannot preview tab"))
                    .ok()?;
                self.pages[index] = Some(Candidate::new(request));
            }
            let page = self.pages[index].as_ref().unwrap();
            let request = page.request;
            if self.finished(world, request) {
                return None;
            }
            if page.surfaces.is_some() {
                ready &= world
                    .resource::<RouterNavigation>()
                    .preview_is_visible(self.router, request);
                continue;
            }
            ready = false;
            let Some(context) = world
                .resource::<RouterNavigation>()
                .preview_context(self.router, request)
                .cloned()
            else {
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

    fn finished(&self, world: &World, request: NavigationRequestId) -> bool {
        matches!(world.resource::<RouterSnapshots>().request(self.router, request),
            RequestLookup::Found(value) if matches!(value.status(), RequestStatus::Succeeded | RequestStatus::Failed(_)))
    }

    fn paint(&mut self, world: &mut World, wanted: Positions) {
        for &mount in &self.source_mounts {
            motion::set_page_translation(world, mount, 100. * self.shown.offset(self.origin));
        }
        for (index, page) in self.pages.iter_mut().enumerate() {
            let Some(page) = page else { continue };
            let Some(surfaces) = &page.surfaces else { continue };
            // A newly visible preview may already have been superseded by a
            // reversal. Move it off screen before the router hides it.
            if page.visible
                && world
                    .resource::<RouterNavigation>()
                    .preview_is_visible(self.router, page.request)
            {
                let x = 100. * self.shown.offset(index as u8);
                for &surface in surfaces {
                    motion::set_page_translation(world, surface, x);
                }
            }
            let visible = self.shown.0[index].is_some() || wanted.0[index].is_some();
            if visible != page.visible {
                world
                    .resource_mut::<RouterNavigation>()
                    .set_preview_visible(self.router, page.request, visible);
                page.visible = visible;
            }
        }
    }

    fn restore(self, world: &mut World) {
        for &mount in &self.source_mounts {
            motion::set_page_translation(world, mount, 0.0);
        }
        let mut router = world.resource_mut::<RouterNavigation>();
        for page in self.pages.into_iter().flatten() {
            router.cancel_preview(self.router, page.request);
        }
        world.write_message(RequestRedraw);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_release_brings_in_only_the_destination_at_the_visible_edge() {
        // Queue still fills 75% of the viewport when the finger flicks
        // back to Home. Music must never be mounted just for this settle.
        let mut release = Positions::at(2.25).landing(0);
        let (first, _) = release.sample(Duration::ZERO, false);
        assert_eq!(first.0, [Some(-1.25), None, Some(-0.25), Some(0.75)]);
        let (last, done) = release.sample(Duration::from_millis(250), false);
        assert!(done);
        assert_eq!(last.offset(0), 0.);
        assert_eq!(last.offset(2), 1.);
    }
}
