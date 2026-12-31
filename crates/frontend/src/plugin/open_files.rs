//! Native document callbacks and ordinary instance activation share one inbox.
use crossbeam_channel::{Receiver, Sender};
use lianyin_share::frontend_wake::{ForegroundActivation, FrontendWakeHandle};

#[cfg(target_os = "android")]
mod android;
#[cfg(target_os = "ios")]
mod ios;
#[cfg(target_os = "macos")]
mod macos;

/// Native callbacks and the local control socket use the same send/wake
/// operation, including before the first UI frame has registered a callback.
#[derive(Clone)]
pub struct ForegroundSender {
    requests: Sender<ForegroundActivation>,
    wake: FrontendWakeHandle,
}

impl ForegroundSender {
    pub fn send(&self, request: ForegroundActivation) -> Result<(), String> {
        self.requests
            .send(request)
            .map_err(|_| "foreground window closed".to_owned())?;
        // Once queued, a missing startup wake is not a failed delivery.
        if let Err(error) = self.wake.wake() {
            tracing::debug!(%error, "Foreground request queued without a wake");
        }
        Ok(())
    }
}

#[derive(bevy::prelude::Resource)]
#[cfg_attr(any(target_os = "android", target_vendor = "apple"), derive(Clone))]
pub struct ForegroundInbox {
    requests: Receiver<ForegroundActivation>,
    wake: FrontendWakeHandle,
}

impl ForegroundInbox {
    pub fn wake_handle(&self) -> FrontendWakeHandle {
        self.wake.clone()
    }

    /// Report whether the window should surface now. Only file requests
    /// need to wait for playback authority, in their original batch order.
    pub(crate) fn drain_into(&self, pending: &mut Vec<ForegroundActivation>) -> bool {
        if self.requests.is_empty() {
            return false;
        }
        pending.extend(self.requests.try_iter().filter(|request| !request.is_window_only()));
        true
    }
}

pub(crate) fn new_channel() -> (ForegroundSender, ForegroundInbox) {
    let (tx, rx) = crossbeam_channel::unbounded();
    let wake = FrontendWakeHandle::default();
    (
        ForegroundSender {
            requests: tx,
            wake: wake.clone(),
        },
        ForegroundInbox { requests: rx, wake },
    )
}

// GameActivity can deliver its first Intent before android_main runs.
#[cfg(any(target_os = "android", target_vendor = "apple"))]
static CHANNEL: std::sync::LazyLock<(ForegroundSender, ForegroundInbox)> = std::sync::LazyLock::new(new_channel);

pub fn channel() -> (ForegroundSender, ForegroundInbox) {
    #[cfg(target_os = "macos")]
    macos::install();
    #[cfg(target_os = "ios")]
    ios::install();
    #[cfg(any(target_os = "android", target_vendor = "apple"))]
    return CHANNEL.clone();
    #[cfg(not(any(target_os = "android", target_vendor = "apple")))]
    new_channel()
}

#[cfg(any(target_os = "android", target_vendor = "apple"))]
fn deliver(request: ForegroundActivation) {
    if let Err(error) = CHANNEL.0.send(request) {
        tracing::warn!(%error, "Unable to deliver the selected audio");
    }
}
