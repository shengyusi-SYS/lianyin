//! One continuous spring drives both the pressed lens and drag previews.
//! The four tabs keep their layout and hit boxes as the lens passes over them.

use super::{LensLight, NAV_SECTIONS, NavItem, ShellMotion, ShellToolbarMetrics, motion, preview::Gesture};
use crate::router_setup::PageNavigationState;
use bevy::{color::Mix, prelude::*, window::RequestRedraw};
use ui_widget::{UiTheme, tokens};

const LAST_SLOT: f32 = (NAV_SECTIONS.len() - 1) as f32;

#[derive(Default)]
struct Spring {
    value: f32,
    velocity: f32,
}

impl Spring {
    fn step(&mut self, goal: f32, rate: f32, damping: f32, dt: f32) -> f32 {
        let acceleration = rate * (rate * (goal - self.value) - 2. * damping * self.velocity);
        self.velocity += acceleration * dt;
        self.value += self.velocity * dt;
        if (self.value - goal).abs() < 0.0004 && self.velocity.abs() < 0.012 {
            self.value = goal;
            self.velocity = 0.;
        }
        acceleration
    }
}

/// Travel is measured in tab spacings. Only the small end pull uses logical px.
#[derive(Default, Resource)]
pub(super) struct Lens {
    travel: Spring,
    lift: Spring,
    stretch: Spring,
    edge: Spring,
    active: bool,
    raised: bool,
}

#[derive(Clone, Copy)]
pub(super) struct Aim {
    pub slot: f32,
    pub pull: f32,
    pub follow: bool,
    pub held: bool,
}

impl Lens {
    pub(super) fn is_active(&self) -> bool {
        self.active
    }

    pub(super) fn press(&mut self, from: u8) {
        if !self.active {
            self.travel.value = f32::from(from);
        }
        self.active = true;
        self.raised = true;
    }

    pub(super) fn slot(&self) -> f32 {
        self.travel.value.clamp(0., LAST_SLOT)
    }

    fn settled(&self, aim: Aim) -> bool {
        self.travel.value == aim.slot
            && self.stretch.value == 0.
            && self.edge.value == aim.pull
            && self.lift.value == if aim.held { 1. } else { 0. }
            && self.raised == aim.held
    }

    // Same integration as the reference lens. A slow page mount must not feed
    // an unbounded time step into the spring, or reset velocity on reversal.
    fn advance(&mut self, aim: Aim, delta: f32) -> bool {
        let (rate, damping) = if aim.follow && aim.held {
            (44., 0.86)
        } else {
            (27., 0.74)
        };
        let mut remaining = delta.min(0.05);
        while remaining > 0. {
            let dt = remaining.min(1. / 180.);
            remaining -= dt;
            let acceleration = self.travel.step(aim.slot, rate, damping, dt);
            let speed = self.travel.velocity;
            let braking = (-speed.signum() * acceleration).max(0.);
            let strain = 0.26 * (speed.abs() / 5.).tanh() - 0.19 * (braking / 80.).tanh();
            self.stretch.step(strain, 30., 0.54, dt);
            self.edge.step(aim.pull, 27., 0.74, dt);
            if !aim.held && self.lift.value >= 0.95 && (self.travel.value - aim.slot).abs() < 0.05 {
                self.raised = false;
            }
            self.lift.step(if self.raised { 1. } else { 0. }, 26., 0.7, dt);
        }
        let moving = !self.settled(aim);
        self.active = moving || aim.held;
        moving
    }
}

pub(super) fn animate(
    mut lens: ResMut<Lens>,
    navigation: Res<PageNavigationState>,
    scrub: Res<Gesture>,
    time: Res<Time<Real>>,
    mut redraw: MessageWriter<RequestRedraw>,
) {
    if !lens.active {
        return;
    }
    let aim = scrub.aim().or_else(|| {
        let slot = motion::nav_slot(&navigation.current()?.route_id)?;
        Some(Aim {
            slot: f32::from(slot),
            pull: 0.,
            follow: false,
            held: false,
        })
    });
    let Some(aim) = aim else {
        *lens = Lens::default();
        return;
    };
    if !(aim.held && lens.settled(aim)) && lens.advance(aim, time.delta_secs()) {
        redraw.write(RequestRedraw);
    }
}

pub(super) fn project(
    lens: Res<Lens>,
    navigation: Res<PageNavigationState>,
    motion: Res<ShellMotion>,
    scrub: Res<Gesture>,
    metrics: Res<ShellToolbarMetrics>,
    theme: Option<Res<UiTheme>>,
    items: Query<(&NavItem, &Children)>,
    mut contents: Query<&mut TextColor>,
    mut capsules: Query<(&ComputedNode, &mut UiTransform, &mut Visibility, &mut LensLight)>,
) {
    let Ok((node, mut transform, mut visibility, mut light)) = capsules.single_mut() else {
        return;
    };
    if !lens.is_changed()
        && !motion.is_changed()
        && !navigation.is_changed()
        && !metrics.is_changed()
        && !scrub.is_changed()
        && !light.is_added()
        && !theme.as_ref().is_some_and(|theme| theme.is_changed())
    {
        return;
    }
    let selected = navigation.current().and_then(|page| motion::nav_slot(&page.route_id));
    let position = if lens.active {
        Some(lens.slot())
    } else {
        scrub
            .aim()
            .map(|aim| aim.slot.round())
            .or_else(|| motion.tab_position())
            .or_else(|| selected.map(f32::from))
    };
    visibility.set_if_neq(if position.is_some() {
        Visibility::Inherited
    } else {
        Visibility::Hidden
    });
    let lift = lens.lift.value;
    let stretch = lens.stretch.value;
    let x = position.unwrap_or(0.);
    let scale = Vec2::new(1. + 0.14 * lift + stretch, 1. + 0.24 * lift - 0.9 * stretch);
    let edge = if metrics.inline { 2. } else { 5. };
    let shift = lens.edge.value.clamp(-edge, edge);
    // Offset the scaling pivot toward the outer edge in the combined bar.
    let pivot = if metrics.inline {
        (x - LAST_SLOT * 0.5) * 0.25 * (8. * stretch).clamp(0., 1.)
    } else {
        0.
    };
    let width = node.size().x * node.inverse_scale_factor();
    let mut pose = UiTransform::from_scale(scale);
    pose.translation.x = if width > 0. {
        percent(100. * (x + (1. - scale.x) * pivot + shift / width))
    } else {
        percent(100. * x)
    };
    transform.set_if_neq(pose);
    light.set_if_neq(LensLight {
        lift: lift.clamp(0., 1.),
        direction: (lens.travel.velocity / 5.).tanh(),
    });
    let Some(theme) = theme else { return };
    let muted = theme.color(&tokens::TEXT_MUTED).to_srgba();
    let accent = theme.color(&tokens::BUTTON_PRIMARY_BG).to_srgba();
    for (item, children) in &items {
        let coverage = if position.is_some() {
            (1. - (f32::from(item.slot) - x).abs()).max(0.)
        } else {
            0.
        };
        let share = coverage * coverage * (3. - 2. * coverage);
        let ink = TextColor(muted.mix(&accent, share).into());
        for child in children.iter() {
            if let Ok(mut color) = contents.get_mut(child) {
                color.set_if_neq(ink);
            }
        }
    }
}
