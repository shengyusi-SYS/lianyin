//! One current-baseline read owner shared by lifecycle and page hydration.
//! Invoke settlement and installation are separate; neither starts playback.
use bevy::prelude::Resource;
use lianyin_share::structs::invoke::{InvokeSenderTrait, Ivk, RefreshCurrentPlaybackBaselineInvoke};
use tokio::sync::{mpsc, watch};
use uuid::Uuid;

use crate::{
    application_visibility::{ActivityVisibility, ActivityVisibilityState},
    invoke_sender::InvokeSender,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Requested,
    Running,
    Done(bool),
}

#[derive(Clone, Copy, Debug)]
struct Request {
    cycle: Uuid,
    id: Uuid,
    stage: Stage,
    installed: Option<bool>,
}

impl Request {
    fn new() -> Self {
        let id = Uuid::new_v4();
        Self {
            cycle: id,
            id,
            stage: Stage::Requested,
            installed: None,
        }
    }
}

#[derive(Clone)]
struct Input {
    visible: bool,
    lifecycle_generation: u64,
    request: Option<Request>,
}

#[derive(Resource, Clone)]
pub(crate) struct PlaybackRecovery(watch::Sender<Input>);

impl Default for PlaybackRecovery {
    fn default() -> Self {
        Self(
            watch::channel(Input {
                visible: true,
                lifecycle_generation: 0,
                request: None,
            })
            .0,
        )
    }
}

impl PlaybackRecovery {
    #[cfg(test)]
    pub(crate) async fn wait_settled(&self) -> bool {
        let mut changes = self.0.subscribe();
        loop {
            if let Some(Request {
                stage: Stage::Done(success),
                ..
            }) = changes.borrow_and_update().request
            {
                return success;
            }
            changes.changed().await.expect("recovery owner remains alive");
        }
    }
    /// A retained page joins an existing calibration instead of starting a
    /// second read. A later activation may request another failed/missing seed.
    pub(crate) fn request(&self) {
        self.0.send_if_modified(|input| {
            if !input.visible
                || input
                    .request
                    .is_some_and(|request| !matches!(request.stage, Stage::Done(_)))
            {
                return false;
            }
            input.request = Some(Request::new());
            true
        });
    }

    pub(super) fn visibility(&self, state: ActivityVisibilityState) {
        self.0.send_if_modified(|input| {
            let visible = state.visibility() != ActivityVisibility::Hidden;
            let recover = visible && state.recovery_generation() > input.lifecycle_generation;
            let changed = input.visible != visible || recover;
            input.visible = visible;
            input.lifecycle_generation = state.recovery_generation();
            if recover {
                input.request = Some(Request::new());
            }
            changed
        });
    }

    pub(super) fn accepts(&self, request_id: Uuid) -> bool {
        let input = self.0.borrow();
        input.visible
            && input
                .request
                .is_some_and(|request| request.id == request_id && request.stage == Stage::Running)
    }

    pub(super) fn installed(&self, request_id: Uuid, accepted: bool) -> bool {
        self.0.send_if_modified(|input| {
            if !input.visible {
                return false;
            }
            let Some(request) = input
                .request
                .as_mut()
                .filter(|request| request.id == request_id && request.stage == Stage::Running)
            else {
                return false;
            };
            if request.installed.is_some() {
                return false;
            }
            request.installed = Some(accepted);
            true
        })
    }

    fn is_current(&self, cycle: Uuid) -> bool {
        let input = self.0.borrow();
        input.visible && input.request.is_some_and(|request| request.cycle == cycle)
    }

    fn begin(&self, cycle: Uuid, id: Uuid) -> bool {
        self.0.send_if_modified(|input| {
            if !input.visible {
                return false;
            }
            let Some(request) = input.request.as_mut().filter(|request| request.cycle == cycle) else {
                return false;
            };
            request.id = id;
            request.stage = Stage::Running;
            request.installed = None;
            true
        })
    }

    fn finish(&self, cycle: Uuid, success: bool) {
        self.0.send_if_modified(|input| {
            let Some(request) = input.request.as_mut().filter(|request| request.cycle == cycle) else {
                return false;
            };
            request.stage = Stage::Done(success);
            true
        });
    }

    pub(super) async fn run(&self, backend: mpsc::WeakSender<Ivk>) {
        let mut changed = self.0.subscribe();
        loop {
            let request = loop {
                let request = {
                    let input = changed.borrow_and_update();
                    input
                        .request
                        .filter(|request| input.visible && request.stage == Stage::Requested)
                };
                if let Some(request) = request {
                    break request;
                }
                if changed.changed().await.is_err() {
                    return;
                }
            };
            for attempt in 0..2 {
                let id = if attempt == 0 { request.id } else { Uuid::new_v4() };
                if !self.begin(request.cycle, id) {
                    break;
                }
                let Some(ivk_tx) = backend.upgrade() else {
                    return;
                };
                // Keep this read until its original bounded backend owner
                // settles, even when a newer lifecycle replaces the demand.
                let result = InvokeSender { ivk_tx }
                    .refresh_current_playback_baseline(RefreshCurrentPlaybackBaselineInvoke { request_id: id })
                    .await;
                if !self.is_current(request.cycle) {
                    break;
                }
                let installed = if result.is_ok() {
                    loop {
                        let current = {
                            let input = changed.borrow_and_update();
                            input
                                .request
                                .filter(|current| input.visible && current.cycle == request.cycle && current.id == id)
                        };
                        let Some(current) = current else {
                            break None;
                        };
                        if let Some(installed) = current.installed {
                            break Some(installed);
                        }
                        if changed.changed().await.is_err() {
                            return;
                        }
                        if !self.is_current(request.cycle) {
                            break None;
                        }
                    }
                } else {
                    tracing::debug!(request_id = %id, error = ?result.err(), "Playback baseline read failed");
                    Some(false)
                };
                let Some(installed) = installed else {
                    break;
                };
                if installed || attempt == 1 {
                    self.finish(request.cycle, installed);
                    if !installed {
                        tracing::warn!(request_id = %id, "Playback baseline calibration failed after retry");
                    }
                    break;
                }
                let delay = tokio::time::sleep(std::time::Duration::from_millis(200));
                tokio::pin!(delay);
                loop {
                    tokio::select! {
                        _ = &mut delay => break,
                        result = changed.changed() => {
                            if result.is_err() { return; }
                            if !self.is_current(request.cycle) { break; }
                        }
                    }
                }
                if !self.is_current(request.cycle) {
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
