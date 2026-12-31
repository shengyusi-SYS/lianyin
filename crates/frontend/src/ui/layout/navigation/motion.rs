//! The router owns the entering and leaving surfaces. The shell supplies
//! one horizontal motion for the content and its page-owned toolbar.

use std::time::Duration;

use bevy::{
    curve::{Curve, easing::CubicOutCurve},
    prelude::*,
};
use bevy_ui_router::prelude::{
    NavigationRequestId, RouteTransitionCommandsExt, RouteTransitionContext, RouteTransitionDriver, RouteTransitionId,
    RouteTransitionTarget, TransitionCancelReason, TransitionPreparation,
};

use super::NAV_SECTIONS;
use crate::router_setup::{PageMount, R_PLAYLIST_DETAIL, R_PLAYLISTS, R_SETTINGS, page_section};

const SETTLE: Duration = Duration::from_millis(210);

pub(super) fn nav_slot(route: &str) -> Option<u8> {
    toolbar_slot(page_section(route))
}

// A subpage keeps its tab selected, but supplies its own heading. Both
// queue routes mount the same page-owned filter instead of the global bar.
pub(super) fn toolbar_slot(route: &str) -> Option<u8> {
    let root = if route == R_PLAYLIST_DETAIL { R_PLAYLISTS } else { route };
    NAV_SECTIONS
        .iter()
        .position(|section| *section == root)
        .map(|slot| slot as u8)
}

// Settings slides in from the right, but never takes a slot on the navigation bar.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Section {
    Tab(u8),
    Settings,
}

fn target_section(world: &World, targets: &[RouteTransitionTarget]) -> Option<(Section, Option<u8>)> {
    targets.iter().find_map(|target| {
        let route = world.get::<PageMount>(target.content())?.route;
        let section = match page_section(route) {
            R_SETTINGS => Section::Settings,
            _ => Section::Tab(nav_slot(route)?),
        };
        Some((section, toolbar_slot(route)))
    })
}

pub(crate) struct ShellTransitionDriver;

#[derive(Resource, Default)]
pub(crate) struct ShellMotion(Option<SectionTransition>);

impl ShellMotion {
    pub(super) fn toolbar_offset(&self, slot: u8) -> Option<f32> {
        self.0.as_ref().map(|motion| {
            if motion.toolbars.contains(&Some(slot)) {
                motion.page_offset(Section::Tab(slot))
            } else {
                1.
            }
        })
    }

    /// Keyboard and history navigation have no pointer spring.
    pub(super) fn tab_position(&self) -> Option<f32> {
        let motion = self.0.as_ref()?;
        let (Section::Tab(start), Section::Tab(end)) = (motion.from, motion.to) else {
            return None;
        };
        Some(f32::from(start).lerp(f32::from(end), motion.progress))
    }

    pub(super) fn is_active(&self) -> bool {
        self.0.is_some()
    }

    pub(crate) fn holds_exit(&self, request: NavigationRequestId) -> bool {
        self.0.as_ref().is_some_and(|motion| motion.request == request)
    }
}

struct SectionTransition {
    id: RouteTransitionId,
    request: NavigationRequestId,
    started: Option<Duration>,
    surfaces: Vec<(Entity, bool)>,
    from: Section,
    to: Section,
    toolbars: [Option<u8>; 2],
    progress: f32,
}

impl SectionTransition {
    /// Only the two actual pages participate, even on a nonadjacent tap.
    fn page_offset(&self, section: Section) -> f32 {
        let direction = if self.to > self.from { 1. } else { -1. };
        if section == self.to {
            direction * (1. - self.progress)
        } else if section == self.from {
            -direction * self.progress
        } else {
            1.
        }
    }
}

impl RouteTransitionDriver for ShellTransitionDriver {
    fn prepare(&mut self, world: &mut World, context: &RouteTransitionContext) -> TransitionPreparation {
        if !world.contains_resource::<ShellMotion>() {
            return TransitionPreparation::Skip;
        }
        if world
            .get_resource::<super::Gesture>()
            .is_some_and(|scrub| scrub.submitted() == Some(context.request()))
        {
            return TransitionPreparation::Skip;
        }
        let (Some((from, from_toolbar)), Some((to, to_toolbar))) = (
            target_section(world, context.leaving()),
            target_section(world, context.entering()),
        ) else {
            return TransitionPreparation::Skip;
        };
        if from == to
            || world
                .get_resource::<super::Gesture>()
                .and_then(|gesture| gesture.press.as_ref())
                .map_or_else(reduce_motion, |press| press.reduced)
        {
            return TransitionPreparation::Skip;
        }

        let distance = if to > from { 100. } else { -100. };
        let mut surfaces = Vec::new();
        for (entering, targets) in [(true, context.entering()), (false, context.leaving())] {
            for target in targets.iter().filter(|target| target.is_outermost()) {
                let entity = target.surface();
                let mut node = world
                    .get_mut::<Node>(entity)
                    .expect("router transition surface has a Node");
                node.position_type = PositionType::Absolute;
                node.left = px(0);
                node.top = px(0);
                node.width = percent(100);
                node.height = percent(100);
                world.get_mut::<UiTransform>(entity).unwrap().translation.x =
                    percent(if entering { distance } else { 0.0 });
                surfaces.push((entity, entering));
            }
        }
        world.resource_mut::<ShellMotion>().0 = Some(SectionTransition {
            id: context.id(),
            request: context.request(),
            started: None,
            surfaces,
            from,
            to,
            toolbars: [from_toolbar, to_toolbar],
            progress: 0.,
        });
        TransitionPreparation::Run { hold_exit: true }
    }

    fn presented(&mut self, world: &mut World, id: &RouteTransitionId) {
        let Some(now) = world.get_resource::<Time<Real>>().map(Time::elapsed) else {
            return;
        };
        if let Some(mut owner) = world.get_resource_mut::<ShellMotion>()
            && let Some(motion) = owner.0.as_mut().filter(|motion| &motion.id == id)
        {
            motion.started = Some(now);
        }
    }

    fn cancelled(&mut self, world: &mut World, id: &RouteTransitionId, _: TransitionCancelReason) {
        if let Some(mut owner) = world.get_resource_mut::<ShellMotion>()
            && owner.0.as_ref().is_some_and(|motion| &motion.id == id)
        {
            owner.0 = None;
        }
    }
}

pub(super) fn animate_shell_transition(
    mut owner: ResMut<ShellMotion>,
    time: Res<Time<Real>>,
    mut surfaces: Query<&mut UiTransform>,
    scrub: Res<super::Gesture>,
    mut redraw: MessageWriter<bevy::window::RequestRedraw>,
    mut commands: Commands,
) {
    let Some(started) = owner.0.as_ref().and_then(|motion| motion.started) else {
        return;
    };
    let motion = owner.0.as_mut().unwrap();
    // Publication precedes mounting and layout. A cold mount can otherwise
    // consume most of the easing curve before the second frame is displayed.
    let mut elapsed = time.elapsed().saturating_sub(started);
    let first_step = Duration::from_secs_f32(1. / 60.);
    if motion.progress == 0. && elapsed > first_step {
        elapsed = first_step;
        motion.started = Some(time.elapsed() - elapsed);
    }
    if scrub.aim().is_some_and(|aim| aim.follow) {
        elapsed = SETTLE;
    }
    motion.progress = settle_progress(elapsed);
    for &(entity, entering) in &motion.surfaces {
        if let Ok(mut transform) = surfaces.get_mut(entity) {
            let slot = if entering { motion.to } else { motion.from };
            let x = percent(100. * motion.page_offset(slot));
            if transform.translation.x != x {
                transform.translation.x = x;
            }
        }
    }
    redraw.write(bevy::window::RequestRedraw);
    if elapsed >= SETTLE {
        let motion = owner.0.take().unwrap();
        commands.finish_route_transition(motion.id);
    }
}

pub(super) fn settle_progress(elapsed: Duration) -> f32 {
    CubicOutCurve.sample_clamped(elapsed.as_secs_f32() / SETTLE.as_secs_f32())
}

pub(super) fn set_page_translation(world: &mut World, surface: Entity, x: f32) {
    if let Some(mut transform) = world.get_mut::<UiTransform>(surface) {
        let x = percent(x);
        if transform.translation.x != x {
            transform.translation.x = x;
        }
    }
}

pub(super) fn reduce_motion() -> bool {
    #[cfg(target_os = "ios")]
    return objc2_ui_kit::UIAccessibilityIsReduceMotionEnabled();
    #[cfg(target_os = "android")]
    {
        use jni::{jni_sig, jni_str, vm::JavaVM};
        let Some(app) = bevy::android::ANDROID_APP.get() else {
            return false;
        };
        // API 26 is the Android baseline. Sample at gesture/route start, never
        // from a frame loop or per preview candidate.
        let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr() as *mut _) };
        return vm
            .attach_current_thread(|env| -> jni::errors::Result<bool> {
                env.call_static_method(
                    jni_str!("android/animation/ValueAnimator"),
                    jni_str!("areAnimatorsEnabled"),
                    jni_sig!(() -> boolean),
                    &[],
                )?
                .z()
            })
            .is_ok_and(|enabled| !enabled);
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    false
}
