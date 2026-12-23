//! Host-independent update requests. Widgets own their timers and visibility;
//! the host supplies a Waker and schedules the nearest real-time deadline.
use bevy::platform::time::Instant;
use bevy::prelude::*;
use std::{
    sync::{Arc, OnceLock},
    task::Waker,
    time::Duration,
};

#[derive(Resource, Default, Clone)]
pub struct UiWake(Arc<OnceLock<Waker>>);

impl From<Waker> for UiWake {
    fn from(waker: Waker) -> Self {
        let wake = Self::default();
        wake.register(waker);
        wake
    }
}

impl UiWake {
    /// The host installs its event-loop Waker once for this App's lifetime.
    pub fn register(&self, waker: Waker) {
        let _ = self.0.set(waker);
    }
    pub fn waker(&self) -> &Waker {
        self.0.get().unwrap_or(Waker::noop())
    }
    pub fn wake(&self) {
        self.waker().wake_by_ref();
    }
    /// Pass to AssetServer's LoadBuilder::with_guard. It is dropped after the
    /// loader has published its result, including failure.
    pub fn guard(&self) -> UiLoadWake {
        UiLoadWake(self.clone())
    }
}

impl std::task::Wake for UiWake {
    fn wake(self: Arc<Self>) {
        self.waker().wake_by_ref();
    }
    fn wake_by_ref(self: &Arc<Self>) {
        self.waker().wake_by_ref();
    }
}

pub struct UiLoadWake(UiWake);
impl Drop for UiLoadWake {
    fn drop(&mut self) {
        self.0.wake();
    }
}

#[derive(Resource, Default)]
pub struct UiUpdateDemand {
    deadline: Option<Instant>,
    interval: Option<Duration>,
}

impl UiUpdateDemand {
    /// Absolute monotonic deadline, independent of the render/update clock.
    pub fn wake_at(&mut self, deadline: Instant) {
        self.deadline = Some(self.deadline.map_or(deadline, |old| old.min(deadline)));
    }
    pub fn update_every(&mut self, interval: Duration) {
        self.interval = Some(self.interval.map_or(interval, |old| old.min(interval)));
    }
    pub fn deadline(&self) -> Option<Instant> {
        self.deadline
    }
    pub fn interval(&self) -> Option<Duration> {
        self.interval
    }
    pub(crate) fn clear(&mut self) {
        self.deadline = None;
        self.interval = None;
    }
}

pub struct UiUpdateDemandPlugin;
impl Plugin for UiUpdateDemandPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<UiWake>()
            .init_resource::<UiUpdateDemand>()
            .add_message::<bevy::window::RequestRedraw>()
            .add_systems(First, clear_demand);
    }
}
fn clear_demand(mut demand: ResMut<UiUpdateDemand>) {
    if demand.deadline.is_some() || demand.interval.is_some() {
        demand.clear();
    }
}

pub(crate) fn install(app: &mut App) {
    if !app.is_plugin_added::<UiUpdateDemandPlugin>() {
        app.add_plugins(UiUpdateDemandPlugin);
    }
}
